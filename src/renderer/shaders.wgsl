// =============================================================================
// Spotlight GPU Shaders (WGSL)
// 1. Dual-Kawase blur (downsample + upsample) for smooth frosted backdrop
// 2. macOS 26 Tahoe Liquid Glass with analytic G^2 continuous squircle SDF,
//    optical edge refraction + chromatic dispersion, specular rim, and drop shadow
// 3. Instanced continuous-squircle UI primitives (selection pills, chips, cards)
// 4. Textured quads (HiDPI glyph atlas & RGBA icons/thumbnails with squircle mask)
// =============================================================================

struct FullscreenOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> FullscreenOut {
    var out: FullscreenOut;
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

// -----------------------------------------------------------------------------
// Full-Resolution Separable Gaussian Blur (Zero downsampling blockiness!)
// -----------------------------------------------------------------------------

struct BlurParams {
    dir_texel: vec2<f32>, // (1/w, 0) horizontal, (0, 1/h) vertical
    sigma: f32,           // Gaussian standard deviation in texels
    radius: f32,          // integer kernel half-width
}

@group(0) @binding(0) var blur_tex: texture_2d<f32>;
@group(0) @binding(1) var blur_samp: sampler;
@group(0) @binding(2) var<uniform> blur_u: BlurParams;

@fragment
fn fs_gaussian_blur(in: FullscreenOut) -> @location(0) vec4<f32> {
    let r = i32(blur_u.radius);
    let inv_2s2 = 0.5 / max(blur_u.sigma * blur_u.sigma, 0.01);
    var sum = textureSample(blur_tex, blur_samp, in.uv);
    var wsum = 1.0;
    for (var i: i32 = 1; i <= r; i = i + 1) {
        let fi = f32(i);
        let w = exp(-(fi * fi) * inv_2s2);
        let off = blur_u.dir_texel * fi;
        sum += (textureSample(blur_tex, blur_samp, in.uv + off)
              + textureSample(blur_tex, blur_samp, in.uv - off)) * w;
        wsum += 2.0 * w;
    }
    return sum / wsum;
}

// -----------------------------------------------------------------------------
// Continuous Capsule / macOS Liquid Glass SDF
// n = 2.0 -> exact semicircular stadium capsule (pure circular arc)
// n = 2.25..2.4 -> lush macOS 26/27 continuous rounded glass
// -----------------------------------------------------------------------------

fn sd_shape(p: vec2<f32>, half_size: vec2<f32>, r_in: f32, n: f32) -> f32 {
    let r = max(min(r_in, min(half_size.x, half_size.y)), 0.001);
    let q = abs(p) - (half_size - vec2<f32>(r));
    if (q.x <= 0.0 || q.y <= 0.0) {
        return max(q.x, q.y) - r;
    }
    if (n <= 2.02) {
        return length(q) - r;
    }
    let u = q / r;
    let ux = pow(u.x, n);
    let uy = pow(u.y, n);
    let s = max(pow(ux + uy, 1.0 / n), 0.0001);
    let f = s - 1.0;
    let gx = pow(u.x / s, n - 1.0);
    let gy = pow(u.y / s, n - 1.0);
    let grad_len = max(length(vec2<f32>(gx, gy)), 0.0001);
    return (f / grad_len) * r;
}

fn shape_normal(p: vec2<f32>, half_size: vec2<f32>, r: f32, n: f32) -> vec2<f32> {
    let e = 0.5;
    let dx = sd_shape(p + vec2<f32>(e, 0.0), half_size, r, n)
           - sd_shape(p - vec2<f32>(e, 0.0), half_size, r, n);
    let dy = sd_shape(p + vec2<f32>(0.0, e), half_size, r, n)
           - sd_shape(p - vec2<f32>(0.0, e), half_size, r, n);
    let g = vec2<f32>(dx, dy);
    let len = length(g);
    if (len < 0.0001) {
        return vec2<f32>(0.0, -1.0);
    }
    return g / len;
}

fn hash12(p: vec2<f32>) -> f32 {
    var p3 = fract(vec3<f32>(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

fn saturate_color(c: vec3<f32>, amount: f32) -> vec3<f32> {
    let luma = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
    return mix(vec3<f32>(luma), c, amount);
}

// -----------------------------------------------------------------------------
// macOS 26/27 Tahoe Liquid Glass Surface Pass
// Physical 3D convex dome Snell refraction + optical clarity + dual-corner
// anisotropic Fresnel specular rim (no opaque flat border!)
// -----------------------------------------------------------------------------

struct GlassParams {
    canvas_size: vec2<f32>,   // logical px
    glass_pos: vec2<f32>,     // top-left of glass in logical px
    glass_size: vec2<f32>,    // width, height in logical px
    radius: f32,              // corner radius (logical px)
    opacity: f32,             // open/close spring opacity [0..1]
    scale: f32,               // open/close spring scale [0.94..1.0]
    dpi_scale: f32,           // HiDPI factor (e.g. 2.0)
    is_light: f32,            // 0.0 dark, 1.0 light
    has_backdrop: f32,        // 1.0 if real screen backdrop captured
    tint: vec4<f32>,          // glass tint rgba
    accent: vec4<f32>,        // theme accent rgba
}

@group(0) @binding(0) var bg_blur_tex: texture_2d<f32>;
@group(0) @binding(1) var bg_mid_tex: texture_2d<f32>;
@group(0) @binding(2) var bg_samp: sampler;
@group(0) @binding(3) var<uniform> glass: GlassParams;

@fragment
fn fs_liquid_glass(in: FullscreenOut) -> @location(0) vec4<f32> {
    if (glass.opacity <= 0.001) {
        return vec4<f32>(0.0);
    }

    let px = in.uv * glass.canvas_size;
    let center = glass.glass_pos + glass.glass_size * 0.5;
    let half_size = glass.glass_size * 0.5 * glass.scale;
    let radius = glass.radius * glass.scale;
    let rel = px - center;

    // Pure semicircular capsule (n = 2.0) when idle, smoothly transitioning to
    // lush Apple continuous round (n = 2.28) as the card expands!
    let expand_t = smoothstep(64.0, 140.0, glass.glass_size.y);
    let shape_n = mix(2.0, 2.28, expand_t);

    let d = sd_shape(rel, half_size, radius, shape_n);
    let aa = max(0.75 / glass.dpi_scale, 0.35);

    // 1. Subtle floating ambient + tight contact shadow (canvas-edge faded to 0)
    let shadow_rel_wide = rel - vec2<f32>(0.0, 10.0);
    let d_wide = sd_shape(shadow_rel_wide, half_size * 0.985, radius, shape_n);
    let sh_wide = exp(-max(d_wide, 0.0) * 0.075) * 0.22 * smoothstep(-3.0, 2.0, d);

    let shadow_rel_tight = rel - vec2<f32>(0.0, 2.5);
    let d_tight = sd_shape(shadow_rel_tight, half_size * 0.996, radius, shape_n);
    let sh_tight = exp(-max(d_tight, 0.0) * 0.24) * 0.14 * smoothstep(-1.0, 1.0, d);

    let canvas_edge = min(min(px.x, glass.canvas_size.x - px.x),
                          min(px.y, glass.canvas_size.y - px.y));
    let edge_fade = smoothstep(0.0, 18.0, canvas_edge);
    let shadow_alpha = clamp((sh_wide + sh_tight) * glass.opacity * edge_fade, 0.0, 0.34);

    let body_cov = 1.0 - smoothstep(-aa, aa, d);
    if (body_cov <= 0.0005) {
        return vec4<f32>(0.0, 0.0, 0.0, shadow_alpha);
    }

    // 2. Seamless Optical Liquid Glass Lens + Smooth C2 Edge Refraction
    let edge_dist = max(-d, 0.0);
    let bevel_w = min(14.0, min(half_size.x, half_size.y) * 0.45);
    let n2 = shape_normal(rel, half_size, radius, shape_n);

    let u = clamp(edge_dist / max(bevel_w, 1.0), 0.0, 1.0);
    let rim_inv = 1.0 - u;
    let rim_smooth = rim_inv * rim_inv * (3.0 - 2.0 * rim_inv);

    let dome_z = sqrt(max(1.0 - rim_smooth * rim_smooth, 0.20));
    let slope = (rim_smooth / dome_z) * 0.40;
    let N3 = normalize(vec3<f32>(n2 * slope, 1.0));

    let incident = vec3<f32>(0.0, 0.0, -1.0);
    let refr_r = refract(incident, N3, 1.0 / 1.485);
    let refr_g = refract(incident, N3, 1.0 / 1.500);
    let refr_b = refract(incident, N3, 1.0 / 1.515);

    let thickness = 11.5;
    let mag_shift = -rel * 0.008;
    let shift_r = (refr_r.xy / max(-refr_r.z, 0.45)) * thickness + mag_shift;
    let shift_g = (refr_g.xy / max(-refr_g.z, 0.45)) * thickness + mag_shift;
    let shift_b = (refr_b.xy / max(-refr_b.z, 0.45)) * thickness + mag_shift;

    let uv_base = px / glass.canvas_size;
    let inv_size = 1.0 / glass.canvas_size;
    let uv_r = clamp(uv_base + shift_r * inv_size, vec2<f32>(0.002), vec2<f32>(0.998));
    let uv_g = clamp(uv_base + shift_g * inv_size, vec2<f32>(0.002), vec2<f32>(0.998));
    let uv_b = clamp(uv_base + shift_b * inv_size, vec2<f32>(0.002), vec2<f32>(0.998));

    var refracted: vec3<f32>;
    if (glass.has_backdrop > 0.5) {
        let frost_r = textureSample(bg_blur_tex, bg_samp, uv_r).r;
        let frost_g = textureSample(bg_blur_tex, bg_samp, uv_g).g;
        let frost_b = textureSample(bg_blur_tex, bg_samp, uv_b).b;
        refracted = saturate_color(vec3<f32>(frost_r, frost_g, frost_b), 1.18);
    } else {
        refracted = glass.tint.rgb;
    }

    // 3. Uniform Liquid Glass Tint + Adaptive Bright-Background Legibility Guard
    let is_l = glass.is_light > 0.5;
    let bg_luma = dot(refracted, vec3<f32>(0.2126, 0.7152, 0.0722));
    let adaptive_guard = select(
        smoothstep(0.50, 0.92, bg_luma) * 0.24,
        smoothstep(0.45, 0.05, bg_luma) * 0.18,
        is_l,
    );
    let tint_alpha = clamp(glass.tint.a + adaptive_guard, 0.0, 0.72);
    let tint_rgb = select(vec3<f32>(0.0), glass.tint.rgb, is_l);
    var col = mix(refracted, tint_rgb, tint_alpha);

    // 4. Crisp Liquid Glass Hairline Rim (defined on OLED black, clean over bright pages)
    let light_tl = normalize(vec2<f32>(-0.55, -0.835));
    let light_br = normalize(vec2<f32>(0.55, 0.835));
    let spec_tl = pow(max(dot(n2, light_tl), 0.0), 2.1);
    let spec_br = pow(max(dot(n2, light_br), 0.0), 2.3);

    let rim_line = smoothstep(1.25, 0.0, edge_dist);
    let bright_damp = 1.0 - smoothstep(0.60, 0.96, bg_luma) * 0.30;
    let spec_power = select(0.42, 0.54, is_l) * bright_damp;

    let key_rim = rim_line * (0.28 + 0.72 * spec_tl + 0.38 * spec_br) * spec_power;
    let inner_lip = smoothstep(2.0, 0.35, edge_dist) * (1.0 - rim_line * 0.65);
    let lip_lift = refracted * 0.08 * bright_damp
                 * inner_lip * (0.22 + 0.38 * spec_tl + 0.20 * spec_br);

    col += vec3<f32>(1.0) * key_rim + lip_lift;

    let grain = (hash12(px * glass.dpi_scale) - 0.5) * 0.004;
    col = clamp(col + vec3<f32>(grain), vec3<f32>(0.0), vec3<f32>(1.0));

    let body_a = body_cov * glass.opacity;
    let out_rgb = col * body_a;
    let out_a = body_a + shadow_alpha * (1.0 - body_a);
    return vec4<f32>(out_rgb, out_a);
}

// -----------------------------------------------------------------------------
// Instanced Continuous-Squircle UI Primitives
// -----------------------------------------------------------------------------

struct UiGlobals {
    canvas_size: vec2<f32>,
    pivot: vec2<f32>,
    dpi_scale: f32,
    global_alpha: f32,
    scale: f32,
    _pad: f32,
}

@group(0) @binding(0) var<uniform> ui_g: UiGlobals;

struct RectInst {
    @location(0) rect: vec4<f32>,        // x, y, w, h (logical px)
    @location(1) color: vec4<f32>,       // fill rgba
    @location(2) border_color: vec4<f32>,// border rgba
    @location(3) clip_rect: vec4<f32>,   // clip x, y, w, h
    @location(4) params: vec4<f32>,      // radius, border_width, top_spec_alpha, unused
}

struct RectOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) local_px: vec2<f32>,
    @location(1) screen_px: vec2<f32>,
    @location(2) size: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) border_color: vec4<f32>,
    @location(5) clip_rect: vec4<f32>,
    @location(6) params: vec4<f32>,
}

@vertex
fn vs_rect(@builtin(vertex_index) vid: u32, inst: RectInst) -> RectOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    );
    let uv = corners[vid];
    let pad = 2.0;
    let expanded_pos = inst.rect.xy - vec2<f32>(pad);
    let expanded_size = inst.rect.zw + vec2<f32>(pad * 2.0);
    let screen_px = expanded_pos + uv * expanded_size;
    let scaled_px = ui_g.pivot + (screen_px - ui_g.pivot) * ui_g.scale;
    let ndc = vec2<f32>(
        (scaled_px.x / ui_g.canvas_size.x) * 2.0 - 1.0,
        1.0 - (scaled_px.y / ui_g.canvas_size.y) * 2.0,
    );

    var out: RectOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.local_px = screen_px - (inst.rect.xy + inst.rect.zw * 0.5);
    out.screen_px = screen_px;
    out.size = inst.rect.zw;
    out.color = inst.color;
    out.border_color = inst.border_color;
    out.clip_rect = inst.clip_rect;
    out.params = inst.params;
    return out;
}

@fragment
fn fs_rect(in: RectOut) -> @location(0) vec4<f32> {
    // Scissor/clip check
    if (in.clip_rect.z > 0.0 && in.clip_rect.w > 0.0) {
        if (in.screen_px.x < in.clip_rect.x || in.screen_px.y < in.clip_rect.y ||
            in.screen_px.x > in.clip_rect.x + in.clip_rect.z ||
            in.screen_px.y > in.clip_rect.y + in.clip_rect.w) {
            discard;
        }
    }

    let half_size = in.size * 0.5;
    let radius = in.params.x;
    let border_w = in.params.y;
    let top_spec = in.params.z;
    let shape_n = select(in.params.w, 2.0, in.params.w < 1.5);

    let d = sd_shape(in.local_px, half_size, radius, shape_n);
    let aa = max(0.75 / ui_g.dpi_scale, 0.35);
    let cov = 1.0 - smoothstep(-aa, aa, d);
    if (cov <= 0.001) {
        discard;
    }

    var rgb = in.color.rgb;
    var a = in.color.a * cov;

    // Anisotropic Liquid Glass micro-specular rim on frosted pills & selection capsules
    if (top_spec > 0.001) {
        let edge_dist = max(-d, 0.0);
        let n2 = shape_normal(in.local_px, half_size, radius, shape_n);
        let tl = pow(max(dot(n2, normalize(vec2<f32>(-0.55, -0.835))), 0.0), 2.0);
        let br = pow(max(dot(n2, normalize(vec2<f32>(0.55, 0.835))), 0.0), 2.4) * 0.45;
        let rim = smoothstep(1.15, 0.0, edge_dist) * (0.14 + 0.86 * tl + br) * top_spec;
        rgb = mix(rgb, vec3<f32>(1.0), clamp(rim, 0.0, 0.45));
        a = max(a, rim * cov * 0.55);
    }

    // Optional crisp border stroke
    if (border_w > 0.001 && in.border_color.a > 0.001) {
        let inner_cov = 1.0 - smoothstep(-aa, aa, d + border_w);
        let stroke = clamp(cov - inner_cov, 0.0, 1.0);
        let sa = in.border_color.a * stroke;
        rgb = mix(rgb, in.border_color.rgb, clamp(sa / max(a + sa, 0.001), 0.0, 1.0));
        a = max(a, sa);
    }

    let final_a = a * ui_g.global_alpha;
    return vec4<f32>(rgb * final_a, final_a);
}

// -----------------------------------------------------------------------------
// Instanced Textured Quads (HiDPI Text Atlas & Icons / Thumbnails)
// -----------------------------------------------------------------------------

@group(1) @binding(0) var quad_tex: texture_2d<f32>;
@group(1) @binding(1) var quad_samp: sampler;

struct TexInst {
    @location(0) rect: vec4<f32>,      // x, y, w, h (logical px)
    @location(1) uv_rect: vec4<f32>,   // u0, v0, u1, v1
    @location(2) color: vec4<f32>,     // tint rgba (used for R8 glyphs; white for RGBA icons)
    @location(3) clip_rect: vec4<f32>, // clip x, y, w, h
    @location(4) params: vec4<f32>,    // mode (0=R8 glyph, 1=RGBA icon/image), corner_radius, stem_gamma, unused
}

struct TexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) local_px: vec2<f32>,
    @location(2) screen_px: vec2<f32>,
    @location(3) size: vec2<f32>,
    @location(4) color: vec4<f32>,
    @location(5) clip_rect: vec4<f32>,
    @location(6) params: vec4<f32>,
}

@vertex
fn vs_tex(@builtin(vertex_index) vid: u32, inst: TexInst) -> TexOut {
    let corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    );
    let c = corners[vid];
    let screen_px = inst.rect.xy + c * inst.rect.zw;
    let scaled_px = ui_g.pivot + (screen_px - ui_g.pivot) * ui_g.scale;
    let ndc = vec2<f32>(
        (scaled_px.x / ui_g.canvas_size.x) * 2.0 - 1.0,
        1.0 - (scaled_px.y / ui_g.canvas_size.y) * 2.0,
    );
    var out: TexOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.uv = mix(inst.uv_rect.xy, inst.uv_rect.zw, c);
    out.local_px = screen_px - (inst.rect.xy + inst.rect.zw * 0.5);
    out.screen_px = screen_px;
    out.size = inst.rect.zw;
    out.color = inst.color;
    out.clip_rect = inst.clip_rect;
    out.params = inst.params;
    return out;
}

@fragment
fn fs_tex(in: TexOut) -> @location(0) vec4<f32> {
    if (in.clip_rect.z > 0.0 && in.clip_rect.w > 0.0) {
        if (in.screen_px.x < in.clip_rect.x || in.screen_px.y < in.clip_rect.y ||
            in.screen_px.x > in.clip_rect.x + in.clip_rect.z ||
            in.screen_px.y > in.clip_rect.y + in.clip_rect.w) {
            discard;
        }
    }

    var mask = 1.0;
    let corner_r = in.params.y;
    if (corner_r > 0.01) {
        let d = sd_shape(in.local_px, in.size * 0.5, corner_r, 2.35);
        let aa = max(0.75 / ui_g.dpi_scale, 0.35);
        mask = 1.0 - smoothstep(-aa, aa, d);
        if (mask <= 0.001) {
            discard;
        }
    }

    let s = textureSample(quad_tex, quad_samp, in.uv);
    let mode = in.params.x;
    if (mode < 0.5) {
        // R8 coverage glyph with subtle macOS-like stem-darkening gamma curve
        let gamma = max(in.params.z, 0.5);
        let cov = pow(clamp(s.r, 0.0, 1.0), gamma);
        let a = cov * in.color.a * mask * ui_g.global_alpha;
        if (a <= 0.002) {
            discard;
        }
        return vec4<f32>(in.color.rgb * a, a);
    } else {
        // Straight-alpha RGBA icon / image thumbnail
        let rgb = s.rgb * in.color.rgb;
        let a = s.a * in.color.a * mask * ui_g.global_alpha;
        if (a <= 0.002) {
            discard;
        }
        return vec4<f32>(rgb * a, a);
    }
}
