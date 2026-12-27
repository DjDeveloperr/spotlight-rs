pub mod text;

use crate::icons::DecodedIcon;
use bytemuck::{Pod, Zeroable};
use std::collections::HashMap;
use text::TextEngine;

pub const ICON_ATLAS_SIZE: u32 = 2048;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct BlurUniform {
    dir_texel: [f32; 2],
    sigma: f32,
    radius: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct GlassUniform {
    pub canvas_size: [f32; 2],
    pub glass_pos: [f32; 2],
    pub glass_size: [f32; 2],
    pub radius: f32,
    pub opacity: f32,
    pub scale: f32,
    pub dpi_scale: f32,
    pub is_light: f32,
    pub has_backdrop: f32,
    pub tint: [f32; 4],
    pub accent: [f32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct UiGlobalsUniform {
    canvas_size: [f32; 2],
    pivot: [f32; 2],
    dpi_scale: f32,
    global_alpha: f32,
    scale: f32,
    _pad: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct RectInstance {
    pub rect: [f32; 4],         // x, y, w, h (logical px)
    pub color: [f32; 4],        // rgba
    pub border_color: [f32; 4], // rgba
    pub clip_rect: [f32; 4],    // x, y, w, h (0 = no clip)
    pub params: [f32; 4],       // radius, border_width, top_spec_alpha, 0
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct TexInstance {
    pub rect: [f32; 4],      // x, y, w, h (logical px)
    pub uv_rect: [f32; 4],   // u0, v0, u1, v1
    pub color: [f32; 4],     // rgba
    pub clip_rect: [f32; 4], // x, y, w, h (0 = no clip)
    pub params: [f32; 4],    // mode (0=R8 glyph, 1=RGBA icon), corner_radius, stem_gamma, 0
}

#[derive(Debug, Clone, Copy)]
pub struct AtlasEntry {
    pub uv: [f32; 4],
    pub width: u32,
    pub height: u32,
}

pub struct IconAtlas {
    tex: wgpu::Texture,
    pub view: wgpu::TextureView,
    entries: HashMap<String, AtlasEntry>,
    cursor_x: u32,
    cursor_y: u32,
    row_h: u32,
}

impl IconAtlas {
    fn new(device: &wgpu::Device) -> Self {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("icon-atlas"),
            size: wgpu::Extent3d {
                width: ICON_ATLAS_SIZE,
                height: ICON_ATLAS_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            tex,
            view,
            entries: HashMap::new(),
            cursor_x: 1,
            cursor_y: 1,
            row_h: 0,
        }
    }

    pub fn get(&self, key: &str) -> Option<AtlasEntry> {
        self.entries.get(key).copied()
    }

    pub fn insert(&mut self, queue: &wgpu::Queue, key: String, icon: &DecodedIcon) -> Option<AtlasEntry> {
        if let Some(&e) = self.entries.get(&key) {
            return Some(e);
        }
        let w = icon.width;
        let h = icon.height;
        if w == 0 || h == 0 || w > ICON_ATLAS_SIZE - 4 || h > ICON_ATLAS_SIZE - 4 {
            return None;
        }
        if self.cursor_x + w + 2 >= ICON_ATLAS_SIZE {
            self.cursor_x = 1;
            self.cursor_y += self.row_h + 2;
            self.row_h = 0;
        }
        if self.cursor_y + h + 2 >= ICON_ATLAS_SIZE {
            self.entries.clear();
            self.cursor_x = 1;
            self.cursor_y = 1;
            self.row_h = 0;
        }
        let ax = self.cursor_x;
        let ay = self.cursor_y;
        self.cursor_x += w + 2;
        self.row_h = self.row_h.max(h);

        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x: ax, y: ay, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            &icon.rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );

        let inv = 1.0 / ICON_ATLAS_SIZE as f32;
        let entry = AtlasEntry {
            uv: [
                ax as f32 * inv,
                ay as f32 * inv,
                (ax + w) as f32 * inv,
                (ay + h) as f32 * inv,
            ],
            width: w,
            height: h,
        };
        self.entries.insert(key, entry);
        Some(entry)
    }
}

struct BlurTargets {
    width: u32,
    height: u32,
    src_tex: wgpu::Texture,
    src_view: wgpu::TextureView,
    mip_views: Vec<(wgpu::Texture, wgpu::TextureView, u32, u32)>,
}

pub struct DrawList {
    pub glass: GlassUniform,
    pub rects: Vec<RectInstance>,
    pub glyphs: Vec<TexInstance>,
    pub icons: Vec<TexInstance>,
    pub global_alpha: f32,
}

pub struct GpuRenderer {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub format: wgpu::TextureFormat,
    linear_sampler: wgpu::Sampler,

    // Pipelines
    gaussian_blur_pipeline: wgpu::RenderPipeline,
    blur_bgl: wgpu::BindGroupLayout,

    glass_pipeline: wgpu::RenderPipeline,
    glass_bgl: wgpu::BindGroupLayout,
    glass_uniform_buf: wgpu::Buffer,

    rect_pipeline: wgpu::RenderPipeline,
    tex_pipeline: wgpu::RenderPipeline,
    ui_globals_bg: wgpu::BindGroup,
    ui_globals_buf: wgpu::Buffer,
    glyph_tex_bg: wgpu::BindGroup,
    icon_tex_bg: wgpu::BindGroup,

    // Dynamic instance buffers
    rect_buf: wgpu::Buffer,
    rect_cap: usize,
    glyph_buf: wgpu::Buffer,
    glyph_cap: usize,
    icon_buf: wgpu::Buffer,
    icon_cap: usize,

    // Backdrop + blur pyramid
    blur_targets: BlurTargets,
    pub has_backdrop: bool,

    // Text + Icon atlases
    pub text: TextEngine,
    pub icons: IconAtlas,
    pub dpi_scale: f32,
}

impl GpuRenderer {
    pub fn new(dpi_scale: f32) -> Result<Self, String> {
        // Prefer Vulkan directly (Wayland supports PreMultiplied alpha cleanly and avoids
        // initializing an unused GL/EGL context that only reports Opaque). Fall back to GL
        // only when no Vulkan adapter is available.
        let (instance, adapter) = {
            let vk_instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                backends: wgpu::Backends::VULKAN,
                flags: wgpu::InstanceFlags::from_build_config()
                    | wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER,
                ..Default::default()
            });
            if let Some(a) = pollster::block_on(vk_instance.request_adapter(
                &wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: None,
                    force_fallback_adapter: false,
                },
            )) {
                (vk_instance, a)
            } else {
                let gl_instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
                    backends: wgpu::Backends::GL,
                    ..Default::default()
                });
                let a = pollster::block_on(gl_instance.request_adapter(
                    &wgpu::RequestAdapterOptions {
                        power_preference: wgpu::PowerPreference::HighPerformance,
                        compatible_surface: None,
                        force_fallback_adapter: false,
                    },
                ))
                .ok_or_else(|| "No compatible GPU adapter found".to_string())?;
                (gl_instance, a)
            }
        };

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("spotlight-device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| format!("Failed to create GPU device: {e}"))?;

        let format = wgpu::TextureFormat::Bgra8Unorm;
        Self::from_device(instance, adapter, device, queue, format, dpi_scale)
    }

    pub fn from_device(
        instance: wgpu::Instance,
        adapter: wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        format: wgpu::TextureFormat,
        dpi_scale: f32,
    ) -> Result<Self, String> {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("spotlight-shaders"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders.wgsl").into()),
        });

        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear-clamp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        // 1. Dual-Kawase Blur pipelines (Rgba8Unorm perceptual sRGB intermediate targets)
        let blur_format = wgpu::TextureFormat::Rgba8Unorm;
        let blur_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blur-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let blur_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blur-pl"),
            bind_group_layouts: &[&blur_bgl],
            push_constant_ranges: &[],
        });
        let make_blur_pipe = |entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&blur_pl),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_fullscreen"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: blur_format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
                cache: None,
            })
        };
        let gaussian_blur_pipeline = make_blur_pipe("fs_gaussian_blur");

        // Premultiplied alpha blending (matches Wayland compositor alpha_mode = PreMultiplied)
        let premul_blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        };

        // 2. Liquid Glass pass
        let glass_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("glass-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let glass_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("glass-pl"),
            bind_group_layouts: &[&glass_bgl],
            push_constant_ranges: &[],
        });
        let glass_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("glass-pipeline"),
            layout: Some(&glass_pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_fullscreen"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_liquid_glass"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(premul_blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let glass_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("glass-uniform"),
            size: std::mem::size_of::<GlassUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // 3. UI globals bind group
        let ui_globals_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui-globals-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let ui_globals_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ui-globals-buf"),
            size: std::mem::size_of::<UiGlobalsUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ui_globals_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui-globals-bg"),
            layout: &ui_globals_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: ui_globals_buf.as_entire_binding(),
            }],
        });

        // 4. Instanced Squircle Rect pipeline
        let rect_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rect-pl"),
            bind_group_layouts: &[&ui_globals_bgl],
            push_constant_ranges: &[],
        });
        let rect_attrs = wgpu::vertex_attr_array![
            0 => Float32x4,
            1 => Float32x4,
            2 => Float32x4,
            3 => Float32x4,
            4 => Float32x4,
        ];
        let rect_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("rect-pipeline"),
            layout: Some(&rect_pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_rect"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<RectInstance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &rect_attrs,
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_rect"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(premul_blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        // 5. Instanced Textured Quad pipeline (glyphs & icons)
        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("tex-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let tex_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tex-pl"),
            bind_group_layouts: &[&ui_globals_bgl, &tex_bgl],
            push_constant_ranges: &[],
        });
        let tex_attrs = wgpu::vertex_attr_array![
            0 => Float32x4,
            1 => Float32x4,
            2 => Float32x4,
            3 => Float32x4,
            4 => Float32x4,
        ];
        let tex_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("tex-pipeline"),
            layout: Some(&tex_pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_tex"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<TexInstance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &tex_attrs,
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_tex"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(premul_blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let text = TextEngine::new(&device, dpi_scale);
        let icons = IconAtlas::new(&device);

        let glyph_tex_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("glyph-tex-bg"),
            layout: &tex_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&text.atlas_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&linear_sampler),
                },
            ],
        });
        let icon_tex_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("icon-tex-bg"),
            layout: &tex_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&icons.view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&linear_sampler),
                },
            ],
        });

        let rect_cap = 256;
        let glyph_cap = 4096;
        let icon_cap = 128;
        let rect_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rect-instances"),
            size: (rect_cap * std::mem::size_of::<RectInstance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let glyph_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("glyph-instances"),
            size: (glyph_cap * std::mem::size_of::<TexInstance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let icon_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("icon-instances"),
            size: (icon_cap * std::mem::size_of::<TexInstance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let blur_targets = create_blur_targets(&device, 64, 64);

        Ok(Self {
            instance,
            adapter,
            device,
            queue,
            format,
            linear_sampler,
            gaussian_blur_pipeline,
            blur_bgl,
            glass_pipeline,
            glass_bgl,
            glass_uniform_buf,
            rect_pipeline,
            tex_pipeline,
            ui_globals_bg,
            ui_globals_buf,
            glyph_tex_bg,
            icon_tex_bg,
            rect_buf,
            rect_cap,
            glyph_buf,
            glyph_cap,
            icon_buf,
            icon_cap,
            blur_targets,
            has_backdrop: false,
            text,
            icons,
            dpi_scale,
        })
    }

    /// Upload captured screen RGBA8 pixels and run the 4-level Dual-Kawase blur pyramid on GPU.
    pub fn upload_backdrop_rgba(&mut self, width: u32, height: u32, rgba: &[u8]) {
        if width == 0 || height == 0 || rgba.len() < (width * height * 4) as usize {
            return;
        }
        if self.blur_targets.width != width || self.blur_targets.height != height {
            self.blur_targets = create_blur_targets(&self.device, width, height);
        }

        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.blur_targets.src_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

        // Full-resolution Separable Gaussian Blur on native Retina backdrop (zero blockiness!):
        // Pass 1+2: src -> lip_tmp -> lip_blur (sigma = 0.80 logical px, crystal-clear refracting bevel)
        // Pass 3+4: src -> face_tmp -> face_blur (sigma = 6.0 logical px, balanced frosted Liquid Glass)
        let tex_scale = (width as f32 / 1040.0).clamp(0.5, 4.0);
        let lip_sigma = 0.80 * tex_scale;
        let lip_radius = (lip_sigma * 2.8).ceil().clamp(2.0, 14.0);
        let face_sigma = 6.0 * tex_scale;
        let face_radius = (face_sigma * 2.5).ceil().clamp(8.0, 32.0);

        let inv_w = 1.0 / width.max(1) as f32;
        let inv_h = 1.0 / height.max(1) as f32;

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("gaussian-blur-encoder"),
            });

        // 1. Curved-lip optical blur: src -> mip[0] (H) -> mip[1] (V)
        self.run_gaussian_pass(
            &mut encoder,
            &self.blur_targets.src_view,
            &self.blur_targets.mip_views[0].1,
            [inv_w, 0.0],
            lip_sigma,
            lip_radius,
        );
        self.run_gaussian_pass(
            &mut encoder,
            &self.blur_targets.mip_views[0].1,
            &self.blur_targets.mip_views[1].1,
            [0.0, inv_h],
            lip_sigma,
            lip_radius,
        );

        // 2. Interior frosted glass blur: src -> mip[2] (H) -> mip[3] (V)
        self.run_gaussian_pass(
            &mut encoder,
            &self.blur_targets.src_view,
            &self.blur_targets.mip_views[2].1,
            [inv_w, 0.0],
            face_sigma,
            face_radius,
        );
        self.run_gaussian_pass(
            &mut encoder,
            &self.blur_targets.mip_views[2].1,
            &self.blur_targets.mip_views[3].1,
            [0.0, inv_h],
            face_sigma,
            face_radius,
        );

        self.queue.submit(Some(encoder.finish()));
        self.has_backdrop = true;
    }

    fn run_gaussian_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        src_view: &wgpu::TextureView,
        dst_view: &wgpu::TextureView,
        dir_texel: [f32; 2],
        sigma: f32,
        radius: f32,
    ) {
        let u = BlurUniform {
            dir_texel,
            sigma,
            radius,
        };
        let ubuf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("blur-step-u"),
            size: std::mem::size_of::<BlurUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.queue.write_buffer(&ubuf, 0, bytemuck::bytes_of(&u));

        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("blur-step-bg"),
            layout: &self.blur_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(src_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: ubuf.as_entire_binding(),
                },
            ],
        });

        let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("gaussian-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: dst_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        rp.set_pipeline(&self.gaussian_blur_pipeline);
        rp.set_bind_group(0, &bg, &[]);
        rp.draw(0..3, 0..1);
    }

    pub fn render_to_view(
        &mut self,
        target_view: &wgpu::TextureView,
        draw: &DrawList,
        clear_backdrop: bool,
        draw_glass: bool,
    ) {
        // Resize instance buffers if needed
        if draw.rects.len() > self.rect_cap {
            self.rect_cap = draw.rects.len().next_power_of_two();
            self.rect_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rect-instances"),
                size: (self.rect_cap * std::mem::size_of::<RectInstance>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if draw.glyphs.len() > self.glyph_cap {
            self.glyph_cap = draw.glyphs.len().next_power_of_two();
            self.glyph_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("glyph-instances"),
                size: (self.glyph_cap * std::mem::size_of::<TexInstance>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if draw.icons.len() > self.icon_cap {
            self.icon_cap = draw.icons.len().next_power_of_two();
            self.icon_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("icon-instances"),
                size: (self.icon_cap * std::mem::size_of::<TexInstance>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }

        self.queue
            .write_buffer(&self.glass_uniform_buf, 0, bytemuck::bytes_of(&draw.glass));
        let globals = UiGlobalsUniform {
            canvas_size: draw.glass.canvas_size,
            pivot: [
                draw.glass.glass_pos[0] + draw.glass.glass_size[0] * 0.5,
                draw.glass.glass_pos[1] + draw.glass.glass_size[1] * 0.5,
            ],
            dpi_scale: draw.glass.dpi_scale,
            global_alpha: draw.global_alpha,
            scale: draw.glass.scale,
            _pad: 0.0,
        };
        self.queue
            .write_buffer(&self.ui_globals_buf, 0, bytemuck::bytes_of(&globals));

        if !draw.rects.is_empty() {
            self.queue
                .write_buffer(&self.rect_buf, 0, bytemuck::cast_slice(&draw.rects));
        }
        if !draw.glyphs.is_empty() {
            self.queue
                .write_buffer(&self.glyph_buf, 0, bytemuck::cast_slice(&draw.glyphs));
        }
        if !draw.icons.is_empty() {
            self.queue
                .write_buffer(&self.icon_buf, 0, bytemuck::cast_slice(&draw.icons));
        }

        let deep_blur_view = &self.blur_targets.mip_views[3].1; // full-res sigma=7.5 Gaussian face
        let mid_blur_view = &self.blur_targets.mip_views[1].1;  // full-res sigma=2.6 Gaussian lip
        let glass_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("glass-bg"),
            layout: &self.glass_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(deep_blur_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(mid_blur_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.glass_uniform_buf.as_entire_binding(),
                },
            ],
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame-encoder"),
            });

        {
            let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: if clear_backdrop {
                            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                        } else {
                            wgpu::LoadOp::Load
                        },
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            // 1. Liquid Glass surface + drop shadow (skipped when Hyprland compositor plugin renders live 240 Hz glass)
            if draw_glass {
                rp.set_pipeline(&self.glass_pipeline);
                rp.set_bind_group(0, &glass_bg, &[]);
                rp.draw(0..3, 0..1);
            }

            // 2. Concentric squircle UI primitives
            if !draw.rects.is_empty() {
                rp.set_pipeline(&self.rect_pipeline);
                rp.set_bind_group(0, &self.ui_globals_bg, &[]);
                rp.set_vertex_buffer(0, self.rect_buf.slice(..));
                rp.draw(0..6, 0..draw.rects.len() as u32);
            }

            // 3. Icons & thumbnails
            if !draw.icons.is_empty() {
                rp.set_pipeline(&self.tex_pipeline);
                rp.set_bind_group(0, &self.ui_globals_bg, &[]);
                rp.set_bind_group(1, &self.icon_tex_bg, &[]);
                rp.set_vertex_buffer(0, self.icon_buf.slice(..));
                rp.draw(0..6, 0..draw.icons.len() as u32);
            }

            // 4. Crisp HiDPI text glyphs
            if !draw.glyphs.is_empty() {
                rp.set_pipeline(&self.tex_pipeline);
                rp.set_bind_group(0, &self.ui_globals_bg, &[]);
                rp.set_bind_group(1, &self.glyph_tex_bg, &[]);
                rp.set_vertex_buffer(0, self.glyph_buf.slice(..));
                rp.draw(0..6, 0..draw.glyphs.len() as u32);
            }
        }

        self.queue.submit(Some(encoder.finish()));
    }

    /// Render the full Spotlight frame composited over a backdrop RGBA image and save as PNG
    /// (used for visual verification and debugging).
    pub fn render_offscreen_png(
        &mut self,
        phys_w: u32,
        phys_h: u32,
        backdrop_rgba: &[u8],
        draw: &DrawList,
        out_path: &std::path::Path,
    ) -> Result<(), String> {
        self.upload_backdrop_rgba(phys_w, phys_h, backdrop_rgba);

        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen-target"),
            size: wgpu::Extent3d {
                width: phys_w,
                height: phys_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        // Pre-fill offscreen target with the backdrop (converted RGBA -> BGRA) so we see
        // the exact live composition over the real desktop!
        let mut bgra = backdrop_rgba.to_vec();
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &bgra,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(phys_w * 4),
                rows_per_image: Some(phys_h),
            },
            wgpu::Extent3d {
                width: phys_w,
                height: phys_h,
                depth_or_array_layers: 1,
            },
        );

        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.render_to_view(&view, draw, false, true);

        // Read back pixels
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let unpadded = phys_w * 4;
        let padded = unpadded.div_ceil(align) * align;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: (padded * phys_h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("readback-enc"),
            });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(phys_h),
                },
            },
            wgpu::Extent3d {
                width: phys_w,
                height: phys_h,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(enc.finish()));

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.device.poll(wgpu::Maintain::Wait);
        rx.recv()
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("{e:?}"))?;

        let mapped = slice.get_mapped_range();
        let mut out_rgba = vec![0u8; (phys_w * phys_h * 4) as usize];
        for y in 0..phys_h as usize {
            let src_row = &mapped[y * padded as usize..y * padded as usize + unpadded as usize];
            let dst_row = &mut out_rgba[y * unpadded as usize..(y + 1) * unpadded as usize];
            for (src, dst) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = 255;
            }
        }
        drop(mapped);
        readback.unmap();

        image::save_buffer(out_path, &out_rgba, phys_w, phys_h, image::ColorType::Rgba8)
            .map_err(|e| format!("Failed saving PNG: {e}"))?;
        Ok(())
    }
}

fn create_blur_targets(device: &wgpu::Device, w: u32, h: u32) -> BlurTargets {
    let fmt = wgpu::TextureFormat::Rgba8Unorm;
    let make = |label: &str, tw: u32, th: u32| {
        let tw = tw.max(2);
        let th = th.max(2);
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: tw,
                height: th,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: fmt,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        (tex, view, tw, th)
    };

    let (src_tex, src_view, _, _) = make("backdrop-src", w, h);
    let mip_views = vec![
        make("lip-tmp", w, h),   // [0] horizontal sigma=2.6
        make("lip-blur", w, h),  // [1] vertical sigma=2.6 (curved-rim crystal refraction)
        make("face-tmp", w, h),  // [2] horizontal sigma=7.5
        make("face-blur", w, h), // [3] vertical sigma=7.5 (creamy full-res glass interior)
    ];

    BlurTargets {
        width: w,
        height: h,
        src_tex,
        src_view,
        mip_views,
    }
}
