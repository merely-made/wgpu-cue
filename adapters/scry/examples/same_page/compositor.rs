// SPDX-License-Identifier: MPL-2.0
use std::borrow::Cow;
pub(super) struct Blit {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
}
pub(super) fn readback_surface(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> std::result::Result<(String, Vec<u8>), String> {
    let format = texture.format();
    if !matches!(
        format,
        wgpu::TextureFormat::Rgba8Unorm
            | wgpu::TextureFormat::Rgba8UnormSrgb
            | wgpu::TextureFormat::Bgra8Unorm
            | wgpu::TextureFormat::Bgra8UnormSrgb
    ) {
        return Err(format!(
            "unsupported surface format for RGBA readback: {format:?}"
        ));
    }
    let row = width.checked_mul(4).ok_or("surface row overflow")?;
    let stride =
        row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Cue host compositor output readback"),
        size: u64::from(stride) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("Cue host compositor output readback"),
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);
    let (sender, receiver) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result.map_err(|error| error.to_string()));
        });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|error| error.to_string())?;
    receiver.recv().map_err(|error| error.to_string())??;
    let mapped = buffer
        .slice(..)
        .get_mapped_range()
        .map_err(|error| error.to_string())?;
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    let mut hash = 0xcbf29ce484222325_u64;
    let mut unique = std::collections::HashSet::new();
    let mut nonblack = 0_u64;
    for y in 0..height {
        for x in 0..width {
            let offset = y as usize * stride as usize + x as usize * 4;
            let source = &mapped[offset..offset + 4];
            let pixel = if matches!(
                format,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
            ) {
                [source[2], source[1], source[0], source[3]]
            } else {
                [source[0], source[1], source[2], source[3]]
            };
            rgba.extend_from_slice(&pixel);
            if x % 16 == 0 && y % 16 == 0 {
                unique.insert(pixel);
                if pixel[..3] != [0, 0, 0] {
                    nonblack += 1;
                }
                for channel in pixel {
                    hash = (hash ^ u64::from(channel)).wrapping_mul(0x100000001b3);
                }
            }
        }
    }
    let pixel_at = |x: u32, y: u32| {
        let offset = (y as usize * width as usize + x as usize) * 4;
        [rgba[offset], rgba[offset + 1], rgba[offset + 2]]
    };
    let corners = [
        pixel_at(0, 0),
        pixel_at(width - 1, 0),
        pixel_at(0, height - 1),
        pixel_at(width - 1, height - 1),
    ];
    let center = pixel_at(width / 2, height / 2);
    let marker = pixel_at(width.saturating_sub(28), 28);
    let mut corner_contrast = 0_u8;
    for a in corners {
        for b in corners {
            corner_contrast = corner_contrast.max(
                a.into_iter()
                    .zip(b)
                    .map(|(left, right)| left.abs_diff(right))
                    .max()
                    .unwrap_or(0),
            );
        }
    }
    drop(mapped);
    buffer.unmap();
    Ok((
        format!(
            "format={format:?} sampled_unique_colors={} sampled_nonblack={} corner_contrast={corner_contrast} corners={corners:?} center={center:?} marker={marker:?} sampled_fnv64={hash:016x}",
            unique.len(),
            nonblack
        ),
        rgba,
    ))
}

pub(super) fn verifies_embedded_page(summary: &str) -> bool {
    let value = |key: &str| {
        summary
            .split_whitespace()
            .find_map(|part| part.strip_prefix(key))
            .and_then(|value| value.parse::<u32>().ok())
    };
    let marker_ok = summary
        .split_once("marker=[")
        .and_then(|(_, rest)| rest.split_once(']'))
        .and_then(|(channels, _)| {
            let channels = channels
                .split(',')
                .map(|channel| channel.trim().parse::<u8>().ok())
                .collect::<Option<Vec<_>>>()?;
            (channels.len() == 3).then_some(channels)
        })
        .is_some_and(|channels| {
            channels
                .iter()
                .zip([255_u8, 0, 224])
                .all(|(actual, expected)| actual.abs_diff(expected) <= 32)
        });
    value("sampled_unique_colors=").is_some_and(|count| count >= 8)
        && value("corner_contrast=").is_some_and(|contrast| contrast >= 16)
        && marker_ok
}
impl Blit {
    pub(super) fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Cue same-page blit"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(
                r#"
struct V { @builtin(position) p: vec4f, @location(0) uv: vec2f }
@vertex fn vs(@builtin(vertex_index) i: u32) -> V {
  let p = array<vec2f,3>(vec2f(-1.,-1.),vec2f(3.,-1.),vec2f(-1.,3.));
  var out: V; out.p=vec4f(p[i],0.,1.); out.uv=p[i]*vec2f(.5,-.5)+.5; return out;
}
@group(0) @binding(0) var source: texture_2d<f32>;
@fragment fn fs(v: V) -> @location(0) vec4f {
  let size=textureDimensions(source); let p=min(vec2u(v.uv*vec2f(size)),size-1u);
  return textureLoad(source,vec2i(p),0);
}"#,
            )),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Cue same-page texture"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Cue same-page pipeline layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Cue same-page compositor"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self { pipeline, layout }
    }

    pub(super) fn draw(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &wgpu::Texture,
        source: Option<&wgpu::TextureView>,
    ) {
        let bind = source.map(|view| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Cue same-page frame"),
                layout: &self.layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                }],
            })
        });
        let target_view = target.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Cue same-page frame"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Cue same-page frame"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let Some(bind) = &bind {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, bind, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        queue.submit([encoder.finish()]);
    }
}
