use cosmic_text::{
    Attrs, Buffer, CacheKey, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent,
    Weight, Wrap,
};
use std::collections::HashMap;

pub const GLYPH_ATLAS_SIZE: u32 = 2048;

#[derive(Debug, Clone, Copy)]
pub struct GlyphPlacement {
    pub x: f32,      // logical px relative to origin
    pub y: f32,      // logical px relative to origin
    pub w: f32,      // logical px
    pub h: f32,      // logical px
    pub uv: [f32; 4],// u0, v0, u1, v1
}

#[derive(Debug, Clone, Copy)]
struct CachedGlyph {
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
    width: u32,
    height: u32,
    left: i32,
    top: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontFace {
    Sans,
    Mono,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(dead_code)]
pub enum FontWeight {
    Regular,
    Medium,
    Semibold,
    Bold,
}

impl FontWeight {
    fn to_cosmic(self) -> Weight {
        match self {
            FontWeight::Regular => Weight::NORMAL,
            FontWeight::Medium => Weight::MEDIUM,
            FontWeight::Semibold => Weight::SEMIBOLD,
            FontWeight::Bold => Weight::BOLD,
        }
    }
}

pub struct TextEngine {
    font_system: FontSystem,
    swash_cache: SwashCache,
    glyphs: HashMap<CacheKey, Option<CachedGlyph>>,
    // Shelf packer state
    cursor_x: u32,
    cursor_y: u32,
    row_h: u32,
    pub atlas_tex: wgpu::Texture,
    pub atlas_view: wgpu::TextureView,
    dpi_scale: f32,
    sans_family: String,
    mono_family: String,
}

impl TextEngine {
    pub fn new(device: &wgpu::Device, dpi_scale: f32) -> Self {
        let font_system = FontSystem::new();
        let swash_cache = SwashCache::new();

        // Detect best installed UI font: prefer Inter Variable / Inter, else sans-serif
        let mut has_inter = false;
        let mut has_geist_mono = false;
        for face in font_system.db().faces() {
            for (fam, _) in &face.families {
                if fam == "Inter" || fam == "Inter Display" || fam == "Inter Variable" {
                    has_inter = true;
                }
                if fam.contains("GeistMono") {
                    has_geist_mono = true;
                }
            }
        }
        let sans_family = if has_inter {
            "Inter".to_string()
        } else {
            String::new()
        };
        let mono_family = if has_geist_mono {
            "GeistMono Nerd Font".to_string()
        } else {
            String::new()
        };

        let atlas_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph-atlas"),
            size: wgpu::Extent3d {
                width: GLYPH_ATLAS_SIZE,
                height: GLYPH_ATLAS_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let atlas_view = atlas_tex.create_view(&wgpu::TextureViewDescriptor::default());

        Self {
            font_system,
            swash_cache,
            glyphs: HashMap::new(),
            cursor_x: 1,
            cursor_y: 1,
            row_h: 0,
            atlas_tex,
            atlas_view,
            dpi_scale: dpi_scale.max(1.0),
            sans_family,
            mono_family,
        }
    }

    pub fn set_dpi_scale(&mut self, scale: f32) {
        let s = scale.max(1.0);
        if (s - self.dpi_scale).abs() > 0.01 {
            self.dpi_scale = s;
            self.glyphs.clear();
            self.cursor_x = 1;
            self.cursor_y = 1;
            self.row_h = 0;
        }
    }

    fn make_attrs<'a>(
        sans_family: &'a str,
        mono_family: &'a str,
        face: FontFace,
        weight: FontWeight,
    ) -> Attrs<'a> {
        let family = match face {
            FontFace::Sans => {
                if sans_family.is_empty() {
                    Family::SansSerif
                } else {
                    Family::Name(sans_family)
                }
            }
            FontFace::Mono => {
                if mono_family.is_empty() {
                    Family::Monospace
                } else {
                    Family::Name(mono_family)
                }
            }
        };
        Attrs::new().family(family).weight(weight.to_cosmic())
    }

    /// Measure single-line text width in logical pixels.
    pub fn measure_line(&mut self, text: &str, font_size: f32, face: FontFace, weight: FontWeight) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let scale = self.dpi_scale;
        let metrics = Metrics::new(font_size * scale, font_size * 1.25 * scale);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        let attrs = Self::make_attrs(&self.sans_family, &self.mono_family, face, weight);
        buffer.set_text(&mut self.font_system, text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut self.font_system, false);
        let max_w = buffer
            .layout_runs()
            .map(|r| r.line_w)
            .fold(0.0_f32, f32::max);
        max_w / scale
    }

    /// Shape and rasterize a single line of text (with optional ellipsis truncation to `max_width`).
    /// Returns `(glyph placements relative to (0, 0) top-left of line box, measured_width_logical, line_height_logical)`.
    pub fn layout_line(
        &mut self,
        queue: &wgpu::Queue,
        text: &str,
        font_size: f32,
        face: FontFace,
        weight: FontWeight,
        max_width: Option<f32>,
    ) -> (Vec<GlyphPlacement>, f32, f32) {
        if text.is_empty() {
            return (Vec::new(), 0.0, font_size * 1.25);
        }

        let display_text = if let Some(mw) = max_width {
            self.truncate_to_width(text, font_size, face, weight, mw)
        } else {
            text.to_string()
        };

        let scale = self.dpi_scale;
        let line_h_px = (font_size * 1.25 * scale).round();
        let metrics = Metrics::new(font_size * scale, line_h_px);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        buffer.set_wrap(&mut self.font_system, Wrap::None);
        let attrs = Self::make_attrs(&self.sans_family, &self.mono_family, face, weight);
        buffer.set_text(&mut self.font_system, &display_text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let mut placements = Vec::new();
        let mut total_w = 0.0_f32;

        // Collect physical glyphs first so we don't hold immutable borrow of self.font_system
        let mut raw_glyphs = Vec::new();
        for run in buffer.layout_runs() {
            total_w = total_w.max(run.line_w / scale);
            for glyph in run.glyphs.iter() {
                let phys = glyph.physical((0.0, run.line_y), 1.0);
                raw_glyphs.push((phys.cache_key, phys.x, phys.y));
            }
        }

        for (key, gx, gy) in raw_glyphs {
            if let Some(cg) = self.ensure_glyph(queue, key) {
                let x = (gx + cg.left) as f32 / scale;
                let y = (gy - cg.top) as f32 / scale;
                placements.push(GlyphPlacement {
                    x,
                    y,
                    w: cg.width as f32 / scale,
                    h: cg.height as f32 / scale,
                    uv: [cg.u0, cg.v0, cg.u1, cg.v1],
                });
            }
        }

        (placements, total_w, line_h_px / scale)
    }

    /// Shape and rasterize multi-line wrapped text (used in Quick Look preview).
    pub fn layout_multiline(
        &mut self,
        queue: &wgpu::Queue,
        text: &str,
        font_size: f32,
        line_height: f32,
        face: FontFace,
        weight: FontWeight,
        max_width: f32,
        max_height: f32,
    ) -> Vec<GlyphPlacement> {
        if text.is_empty() {
            return Vec::new();
        }
        let scale = self.dpi_scale;
        let metrics = Metrics::new(font_size * scale, line_height * scale);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        buffer.set_wrap(&mut self.font_system, Wrap::WordOrGlyph);
        buffer.set_size(&mut self.font_system, Some(max_width * scale), Some(max_height * scale));
        let attrs = Self::make_attrs(&self.sans_family, &self.mono_family, face, weight);
        buffer.set_text(&mut self.font_system, text, attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut self.font_system, false);

        let mut raw_glyphs = Vec::new();
        for run in buffer.layout_runs() {
            if run.line_y / scale > max_height {
                break;
            }
            for glyph in run.glyphs.iter() {
                let phys = glyph.physical((0.0, run.line_y), 1.0);
                raw_glyphs.push((phys.cache_key, phys.x, phys.y));
            }
        }

        let mut placements = Vec::with_capacity(raw_glyphs.len());
        for (key, gx, gy) in raw_glyphs {
            if let Some(cg) = self.ensure_glyph(queue, key) {
                placements.push(GlyphPlacement {
                    x: (gx + cg.left) as f32 / scale,
                    y: (gy - cg.top) as f32 / scale,
                    w: cg.width as f32 / scale,
                    h: cg.height as f32 / scale,
                    uv: [cg.u0, cg.v0, cg.u1, cg.v1],
                });
            }
        }
        placements
    }

    fn truncate_to_width(
        &mut self,
        text: &str,
        font_size: f32,
        face: FontFace,
        weight: FontWeight,
        max_width: f32,
    ) -> String {
        if self.measure_line(text, font_size, face, weight) <= max_width {
            return text.to_string();
        }
        let chars: Vec<char> = text.chars().collect();
        let mut lo = 0usize;
        let mut hi = chars.len();
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            let cand: String = chars[..mid].iter().collect::<String>() + "…";
            if self.measure_line(&cand, font_size, face, weight) <= max_width {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        if lo == 0 {
            "…".into()
        } else {
            chars[..lo].iter().collect::<String>() + "…"
        }
    }

    fn ensure_glyph(&mut self, queue: &wgpu::Queue, key: CacheKey) -> Option<CachedGlyph> {
        if let Some(&cached) = self.glyphs.get(&key) {
            return cached;
        }

        let img = self.swash_cache.get_image(&mut self.font_system, key).clone();
        let Some(img) = img else {
            self.glyphs.insert(key, None);
            return None;
        };
        let w = img.placement.width;
        let h = img.placement.height;
        if w == 0 || h == 0 {
            self.glyphs.insert(key, None);
            return None;
        }

        // Convert to R8 coverage
        let alpha_bytes: Vec<u8> = match img.content {
            SwashContent::Mask => img.data,
            SwashContent::SubpixelMask => img
                .data
                .chunks_exact(3)
                .map(|c| ((c[0] as u16 + c[1] as u16 + c[2] as u16) / 3) as u8)
                .collect(),
            SwashContent::Color => img
                .data
                .chunks_exact(4)
                .map(|c| c[3])
                .collect(),
        };

        // Shelf pack with 1px padding
        if self.cursor_x + w + 2 >= GLYPH_ATLAS_SIZE {
            self.cursor_x = 1;
            self.cursor_y += self.row_h + 2;
            self.row_h = 0;
        }
        if self.cursor_y + h + 2 >= GLYPH_ATLAS_SIZE {
            // Reset atlas if full
            self.glyphs.clear();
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
                texture: &self.atlas_tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x: ax, y: ay, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            &alpha_bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );

        let inv = 1.0 / GLYPH_ATLAS_SIZE as f32;
        let cg = CachedGlyph {
            u0: ax as f32 * inv,
            v0: ay as f32 * inv,
            u1: (ax + w) as f32 * inv,
            v1: (ay + h) as f32 * inv,
            width: w,
            height: h,
            left: img.placement.left,
            top: img.placement.top,
        };
        self.glyphs.insert(key, Some(cg));
        Some(cg)
    }
}
