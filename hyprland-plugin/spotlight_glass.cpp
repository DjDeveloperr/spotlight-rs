// =============================================================================
// spotlight-glass: Native Hyprland 0.56.2 Real-Time 240 Hz Liquid Glass Plugin
//
// Hooks cleanly via IHyprWindowDecoration (DECORATION_LAYER_UNDER) + EK_CUSTOM
// IPassElement for `class == "spotlight-rs"`. Samples Hyprland's live GPU
// framebuffer directly right before Spotlight's UI composites on top — zero
// CPU copies, zero hall-of-mirrors, true real-time 240 FPS refraction!
// =============================================================================

#include <hyprland/src/plugins/PluginAPI.hpp>
#include <hyprland/src/Compositor.hpp>
#include <hyprland/src/desktop/view/Window.hpp>
#include <hyprland/src/desktop/state/WindowState.hpp>
#include <hyprland/src/render/Renderer.hpp>
#include <hyprland/src/render/OpenGL.hpp>
#include <hyprland/src/render/gl/GLFramebuffer.hpp>
#include <hyprland/src/render/pass/PassElement.hpp>
#include <hyprland/src/render/decorations/IHyprWindowDecoration.hpp>
#include <hyprland/src/event/EventBus.hpp>

#include <GLES3/gl32.h>
#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <string>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

static HANDLE            g_pHandle   = nullptr;
static std::atomic<bool> g_unloading = false;

// -----------------------------------------------------------------------------
// Shared-memory state exchanged with Spotlight (`$XDG_RUNTIME_DIR/spotlight-glass.shm`)
// -----------------------------------------------------------------------------
constexpr uint32_t SPOTLIGHT_SHM_MAGIC   = 0x53504C47u; // "SPLG"
constexpr uint32_t SPOTLIGHT_SHM_VERSION = 1u;

struct SpotlightGlassShm {
    uint32_t magic;
    uint32_t version;
    uint32_t plugin_alive; // 1 while Hyprland plugin is loaded, 0 on unload
    uint32_t active;       // 1 while Spotlight window is visible
    float    canvas_w;     // logical px (1040)
    float    canvas_h;     // logical px (660)
    float    glass_x;      // logical px inside canvas
    float    glass_y;
    float    glass_w;
    float    glass_h;
    float    radius;
    float    opacity;
    float    scale;
    float    is_light;
    float    tint[4];      // rgba
};

static int               g_shmFd  = -1;
static SpotlightGlassShm* g_shm   = nullptr;

static std::string shmPath() {
    const char* rt = std::getenv("XDG_RUNTIME_DIR");
    if (rt && *rt)
        return std::string(rt) + "/spotlight-glass.shm";
    return "/tmp/spotlight-glass-" + std::to_string(geteuid()) + ".shm";
}

static void initShm() {
    std::string path = shmPath();
    g_shmFd = open(path.c_str(), O_RDWR | O_CREAT, 0600);
    if (g_shmFd < 0)
        return;
    if (ftruncate(g_shmFd, sizeof(SpotlightGlassShm)) != 0) {
        close(g_shmFd);
        g_shmFd = -1;
        return;
    }
    void* ptr = mmap(nullptr, sizeof(SpotlightGlassShm), PROT_READ | PROT_WRITE, MAP_SHARED, g_shmFd, 0);
    if (ptr == MAP_FAILED) {
        close(g_shmFd);
        g_shmFd = -1;
        return;
    }
    g_shm = static_cast<SpotlightGlassShm*>(ptr);
    if (g_shm->magic != SPOTLIGHT_SHM_MAGIC || g_shm->version != SPOTLIGHT_SHM_VERSION) {
        std::memset(g_shm, 0, sizeof(SpotlightGlassShm));
        g_shm->magic    = SPOTLIGHT_SHM_MAGIC;
        g_shm->version  = SPOTLIGHT_SHM_VERSION;
        g_shm->canvas_w = 1040.0f;
        g_shm->canvas_h = 660.0f;
    }
    __atomic_store_n(&g_shm->plugin_alive, 1u, __ATOMIC_RELEASE);
}

static void closeShm() {
    if (g_shm) {
        __atomic_store_n(&g_shm->plugin_alive, 0u, __ATOMIC_RELEASE);
        munmap(g_shm, sizeof(SpotlightGlassShm));
        g_shm = nullptr;
    }
    if (g_shmFd >= 0) {
        close(g_shmFd);
        g_shmFd = -1;
    }
}

// -----------------------------------------------------------------------------
// GLES 3.00 Shaders (Exact port of Spotlight's Separable Gaussian + Liquid Glass)
// -----------------------------------------------------------------------------
static const char* FULLSCREEN_VERT = R"(#version 300 es
out vec2 v_uv;
void main() {
    float x = float((gl_VertexID << 1) & 2);
    float y = float(gl_VertexID & 2);
    gl_Position = vec4(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
    v_uv = vec2(x, y);
}
)";

static const char* BLUR_FRAG = R"(#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 fragColor;

uniform sampler2D u_tex;
uniform vec2 u_uv_origin;
uniform vec2 u_uv_size;
uniform vec2 u_uv_min;
uniform vec2 u_uv_max;
uniform vec2 u_dir_texel;
uniform float u_sigma;
uniform float u_radius;

void main() {
    int r = int(u_radius);
    float inv_2s2 = 0.5 / max(u_sigma * u_sigma, 0.01);
    vec2 base_uv = u_uv_origin + v_uv * u_uv_size;
    vec4 sum = texture(u_tex, clamp(base_uv, u_uv_min, u_uv_max));
    float wsum = 1.0;
    for (int i = 1; i <= 32; ++i) {
        if (i > r) break;
        float fi = float(i);
        float w = exp(-(fi * fi) * inv_2s2);
        vec2 off = u_dir_texel * fi;
        sum += (texture(u_tex, clamp(base_uv + off, u_uv_min, u_uv_max))
              + texture(u_tex, clamp(base_uv - off, u_uv_min, u_uv_max))) * w;
        wsum += 2.0 * w;
    }
    fragColor = sum / wsum;
}
)";

static const char* GLASS_FRAG = R"(#version 300 es
precision highp float;
in vec2 v_uv;
out vec4 fragColor;

uniform sampler2D u_blur_tex;
uniform sampler2D u_lip_tex;
uniform vec2 u_canvas_size;
uniform vec2 u_glass_pos;
uniform vec2 u_glass_size;
uniform float u_radius;
uniform float u_opacity;
uniform float u_scale;
uniform float u_dpi_scale;
uniform float u_is_light;
uniform vec4 u_tint;

float sd_shape(vec2 p, vec2 half_size, float r_in, float n) {
    float r = max(min(r_in, min(half_size.x, half_size.y)), 0.001);
    vec2 q = abs(p) - (half_size - vec2(r));
    if (q.x <= 0.0 || q.y <= 0.0) {
        return max(q.x, q.y) - r;
    }
    if (n <= 2.02) {
        return length(q) - r;
    }
    vec2 u = q / r;
    float ux = pow(u.x, n);
    float uy = pow(u.y, n);
    float s = max(pow(ux + uy, 1.0 / n), 0.0001);
    float f = s - 1.0;
    float gx = pow(u.x / s, n - 1.0);
    float gy = pow(u.y / s, n - 1.0);
    float grad_len = max(length(vec2(gx, gy)), 0.0001);
    return (f / grad_len) * r;
}

vec2 shape_normal(vec2 p, vec2 half_size, float r, float n) {
    float e = 0.5;
    float dx = sd_shape(p + vec2(e, 0.0), half_size, r, n)
             - sd_shape(p - vec2(e, 0.0), half_size, r, n);
    float dy = sd_shape(p + vec2(0.0, e), half_size, r, n)
             - sd_shape(p - vec2(0.0, e), half_size, r, n);
    vec2 g = vec2(dx, dy);
    float len = length(g);
    if (len < 0.0001) return vec2(0.0, -1.0);
    return g / len;
}

float hash12(vec2 p) {
    vec3 p3 = fract(vec3(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

vec3 saturate_color(vec3 c, float amount) {
    float luma = dot(c, vec3(0.2126, 0.7152, 0.0722));
    return mix(vec3(luma), c, amount);
}

void main() {
    if (u_opacity <= 0.001) {
        discard;
    }

    vec2 px = v_uv * u_canvas_size;
    vec2 center = u_glass_pos + u_glass_size * 0.5;
    vec2 half_size = u_glass_size * 0.5 * u_scale;
    float radius = u_radius * u_scale;
    vec2 rel = px - center;

    float expand_t = smoothstep(64.0, 140.0, u_glass_size.y);
    float shape_n = mix(2.0, 2.28, expand_t);

    float d = sd_shape(rel, half_size, radius, shape_n);
    float aa = max(0.75 / max(u_dpi_scale, 1.0), 0.35);

    // 1. Subtle floating ambient + tight contact shadow (canvas-edge faded to 0)
    vec2 shadow_rel_wide = rel - vec2(0.0, 10.0);
    float d_wide = sd_shape(shadow_rel_wide, half_size * 0.985, radius, shape_n);
    float sh_wide = exp(-max(d_wide, 0.0) * 0.075) * 0.22 * smoothstep(-3.0, 2.0, d);

    vec2 shadow_rel_tight = rel - vec2(0.0, 2.5);
    float d_tight = sd_shape(shadow_rel_tight, half_size * 0.996, radius, shape_n);
    float sh_tight = exp(-max(d_tight, 0.0) * 0.24) * 0.14 * smoothstep(-1.0, 1.0, d);

    float canvas_edge = min(min(px.x, u_canvas_size.x - px.x),
                            min(px.y, u_canvas_size.y - px.y));
    float edge_fade = smoothstep(0.0, 18.0, canvas_edge);
    float shadow_alpha = clamp((sh_wide + sh_tight) * u_opacity * edge_fade, 0.0, 0.34);

    float body_cov = 1.0 - smoothstep(-aa, aa, d);
    if (body_cov <= 0.0005) {
        if (shadow_alpha <= 0.001) discard;
        fragColor = vec4(0.0, 0.0, 0.0, shadow_alpha);
        return;
    }

    // 2. Seamless Optical Liquid Glass Lens + Smooth C2 Edge Refraction
    // Uniform Gaussian blur across 100% of the glass face (zero sharp-to-blurry
    // cutoff band inside the search bar or edges), with smooth curved-lip Snell
    // refraction confined cleanly to the outer glass bevel.
    float edge_dist = max(-d, 0.0);
    float bevel_w = min(14.0, min(half_size.x, half_size.y) * 0.45);
    vec2 n2 = shape_normal(rel, half_size, radius, shape_n);

    float u = clamp(edge_dist / max(bevel_w, 1.0), 0.0, 1.0);
    float rim_inv = 1.0 - u;
    float rim_smooth = rim_inv * rim_inv * (3.0 - 2.0 * rim_inv);

    float dome_z = sqrt(max(1.0 - rim_smooth * rim_smooth, 0.20));
    float slope = (rim_smooth / dome_z) * 0.40;
    vec3 N3 = normalize(vec3(n2 * slope, 1.0));

    vec3 incident = vec3(0.0, 0.0, -1.0);
    vec3 refr_r = refract(incident, N3, 1.0 / 1.485);
    vec3 refr_g = refract(incident, N3, 1.0 / 1.500);
    vec3 refr_b = refract(incident, N3, 1.0 / 1.515);

    float thickness = 11.5;
    vec2 mag_shift = -rel * 0.008;
    vec2 shift_r = (refr_r.xy / max(-refr_r.z, 0.45)) * thickness + mag_shift;
    vec2 shift_g = (refr_g.xy / max(-refr_g.z, 0.45)) * thickness + mag_shift;
    vec2 shift_b = (refr_b.xy / max(-refr_b.z, 0.45)) * thickness + mag_shift;

    vec2 inv_size = 1.0 / u_canvas_size;
    vec2 uv_r = clamp(v_uv + shift_r * inv_size, vec2(0.002), vec2(0.998));
    vec2 uv_g = clamp(v_uv + shift_g * inv_size, vec2(0.002), vec2(0.998));
    vec2 uv_b = clamp(v_uv + shift_b * inv_size, vec2(0.002), vec2(0.998));

    vec3 refracted = vec3(
        texture(u_blur_tex, uv_r).r,
        texture(u_blur_tex, uv_g).g,
        texture(u_blur_tex, uv_b).b
    );
    refracted = saturate_color(refracted, 1.18);

    // 3. Uniform Liquid Glass Tint + Adaptive Bright-Background Legibility Guard
    // Apply tint uniformly across the entire glass body (never fade tint across
    // the bevel) so there is zero visible shade seam between border and content.
    bool is_l = u_is_light > 0.5;
    float bg_luma = dot(refracted, vec3(0.2126, 0.7152, 0.0722));
    float adaptive_guard = is_l
        ? smoothstep(0.45, 0.05, bg_luma) * 0.18
        : smoothstep(0.50, 0.92, bg_luma) * 0.24;
    float tint_alpha = clamp(u_tint.a + adaptive_guard, 0.0, 0.72);
    // Real dark smoked glass absorbs light rather than emitting gray haze over OLED black
    vec3 tint_rgb = is_l ? u_tint.rgb : vec3(0.0);
    vec3 col = mix(refracted, tint_rgb, tint_alpha);

    // 4. Crisp Liquid Glass Hairline Rim (defined on OLED black, clean over bright pages)
    vec2 light_tl = normalize(vec2(-0.55, -0.835));
    vec2 light_br = normalize(vec2(0.55, 0.835));
    float spec_tl = pow(max(dot(n2, light_tl), 0.0), 2.1);
    float spec_br = pow(max(dot(n2, light_br), 0.0), 2.3);

    float rim_line = smoothstep(1.25, 0.0, edge_dist);
    float bright_damp = 1.0 - smoothstep(0.60, 0.96, bg_luma) * 0.30;
    float spec_power = (is_l ? 0.54 : 0.42) * bright_damp;

    float key_rim = rim_line * (0.28 + 0.72 * spec_tl + 0.38 * spec_br) * spec_power;
    float inner_lip = smoothstep(2.0, 0.35, edge_dist) * (1.0 - rim_line * 0.65);
    vec3 lip_lift = refracted * 0.08 * bright_damp
                  * inner_lip * (0.22 + 0.38 * spec_tl + 0.20 * spec_br);

    col += vec3(1.0) * key_rim + lip_lift;

    float grain = (hash12(px * max(u_dpi_scale, 1.0)) - 0.5) * 0.004;
    col = clamp(col + vec3(grain), vec3(0.0), vec3(1.0));

    float body_a = body_cov * u_opacity;
    vec3 out_rgb = col * body_a;
    float out_a = body_a + shadow_alpha * (1.0 - body_a);
    fragColor = vec4(out_rgb, out_a);
}
)";

// -----------------------------------------------------------------------------
// GPU Pipeline State (lazy-initialized inside Hyprland's EGL context)
// -----------------------------------------------------------------------------
struct SGlassGL {
    bool   ready       = false;
    bool   failed      = false;
    GLuint vao         = 0;
    GLuint blurProg    = 0;
    GLuint glassProg   = 0;

    // Offscreen textures & FBOs (sized to Spotlight physical canvas capW x capH)
    int    texW        = 0;
    int    texH        = 0;
    GLuint srcFbo      = 0, srcTex      = 0; // fallback blit target if currentFB has no texture
    GLuint lipTmpFbo   = 0, lipTmpTex   = 0;
    GLuint lipBlurFbo  = 0, lipBlurTex  = 0;
    GLuint faceTmpFbo  = 0, faceTmpTex  = 0;
    GLuint faceBlurFbo = 0, faceBlurTex = 0;

    // Uniform locations: blur
    GLint uBlurTex      = -1;
    GLint uBlurUvOrigin = -1;
    GLint uBlurUvSize   = -1;
    GLint uBlurUvMin    = -1;
    GLint uBlurUvMax    = -1;
    GLint uBlurDir      = -1;
    GLint uBlurSigma    = -1;
    GLint uBlurRadius   = -1;

    // Uniform locations: glass
    GLint uGlassBlurTex    = -1;
    GLint uGlassLipTex     = -1;
    GLint uGlassCanvasSize = -1;
    GLint uGlassPos        = -1;
    GLint uGlassSize       = -1;
    GLint uGlassRadius     = -1;
    GLint uGlassOpacity    = -1;
    GLint uGlassScale      = -1;
    GLint uGlassDpiScale   = -1;
    GLint uGlassIsLight    = -1;
    GLint uGlassTint       = -1;

    static GLuint compileShader(GLenum type, const char* src) {
        GLuint sh = glCreateShader(type);
        glShaderSource(sh, 1, &src, nullptr);
        glCompileShader(sh);
        GLint ok = 0;
        glGetShaderiv(sh, GL_COMPILE_STATUS, &ok);
        if (!ok) {
            glDeleteShader(sh);
            return 0;
        }
        return sh;
    }

    static GLuint linkProgram(const char* vsrc, const char* fsrc) {
        GLuint vs = compileShader(GL_VERTEX_SHADER, vsrc);
        if (!vs) return 0;
        GLuint fs = compileShader(GL_FRAGMENT_SHADER, fsrc);
        if (!fs) {
            glDeleteShader(vs);
            return 0;
        }
        GLuint prog = glCreateProgram();
        glAttachShader(prog, vs);
        glAttachShader(prog, fs);
        glLinkProgram(prog);
        glDeleteShader(vs);
        glDeleteShader(fs);
        GLint ok = 0;
        glGetProgramiv(prog, GL_LINK_STATUS, &ok);
        if (!ok) {
            glDeleteProgram(prog);
            return 0;
        }
        return prog;
    }

    bool ensureInit() {
        if (ready) return true;
        if (failed) return false;

        glGenVertexArrays(1, &vao);
        blurProg  = linkProgram(FULLSCREEN_VERT, BLUR_FRAG);
        glassProg = linkProgram(FULLSCREEN_VERT, GLASS_FRAG);
        if (!vao || !blurProg || !glassProg) {
            destroy();
            failed = true;
            return false;
        }

        uBlurTex      = glGetUniformLocation(blurProg, "u_tex");
        uBlurUvOrigin = glGetUniformLocation(blurProg, "u_uv_origin");
        uBlurUvSize   = glGetUniformLocation(blurProg, "u_uv_size");
        uBlurUvMin    = glGetUniformLocation(blurProg, "u_uv_min");
        uBlurUvMax    = glGetUniformLocation(blurProg, "u_uv_max");
        uBlurDir      = glGetUniformLocation(blurProg, "u_dir_texel");
        uBlurSigma    = glGetUniformLocation(blurProg, "u_sigma");
        uBlurRadius   = glGetUniformLocation(blurProg, "u_radius");

        uGlassBlurTex    = glGetUniformLocation(glassProg, "u_blur_tex");
        uGlassLipTex     = glGetUniformLocation(glassProg, "u_lip_tex");
        uGlassCanvasSize = glGetUniformLocation(glassProg, "u_canvas_size");
        uGlassPos        = glGetUniformLocation(glassProg, "u_glass_pos");
        uGlassSize       = glGetUniformLocation(glassProg, "u_glass_size");
        uGlassRadius     = glGetUniformLocation(glassProg, "u_radius");
        uGlassOpacity    = glGetUniformLocation(glassProg, "u_opacity");
        uGlassScale      = glGetUniformLocation(glassProg, "u_scale");
        uGlassDpiScale   = glGetUniformLocation(glassProg, "u_dpi_scale");
        uGlassIsLight    = glGetUniformLocation(glassProg, "u_is_light");
        uGlassTint       = glGetUniformLocation(glassProg, "u_tint");

        ready = true;
        return true;
    }

    static bool allocFboTex(GLuint& fbo, GLuint& tex, int w, int h) {
        if (!tex) glGenTextures(1, &tex);
        glBindTexture(GL_TEXTURE_2D, tex);
        glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA8, w, h, 0, GL_RGBA, GL_UNSIGNED_BYTE, nullptr);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        if (!fbo) glGenFramebuffers(1, &fbo);
        glBindFramebuffer(GL_FRAMEBUFFER, fbo);
        glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
        return glCheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE;
    }

    bool ensureTargets(int w, int h) {
        if (w <= 0 || h <= 0) return false;
        if (texW == w && texH == h && lipBlurTex && faceBlurTex) return true;
        bool ok = allocFboTex(srcFbo, srcTex, w, h)
               && allocFboTex(lipTmpFbo, lipTmpTex, w, h)
               && allocFboTex(lipBlurFbo, lipBlurTex, w, h)
               && allocFboTex(faceTmpFbo, faceTmpTex, w, h)
               && allocFboTex(faceBlurFbo, faceBlurTex, w, h);
        if (ok) {
            texW = w;
            texH = h;
        }
        return ok;
    }

    void destroy() {
        auto delFbo = [](GLuint& f) { if (f) { glDeleteFramebuffers(1, &f); f = 0; } };
        auto delTex = [](GLuint& t) { if (t) { glDeleteTextures(1, &t); t = 0; } };
        delFbo(srcFbo);      delTex(srcTex);
        delFbo(lipTmpFbo);   delTex(lipTmpTex);
        delFbo(lipBlurFbo);  delTex(lipBlurTex);
        delFbo(faceTmpFbo);  delTex(faceTmpTex);
        delFbo(faceBlurFbo); delTex(faceBlurTex);
        if (blurProg)  { glDeleteProgram(blurProg);  blurProg  = 0; }
        if (glassProg) { glDeleteProgram(glassProg); glassProg = 0; }
        if (vao)       { glDeleteVertexArrays(1, &vao); vao    = 0; }
        texW = texH = 0;
        ready = false;
    }
};

static SGlassGL g_gl;

// -----------------------------------------------------------------------------
// Saved OpenGL State Guard (leaves Hyprland's GL state cache 100% untouched!)
// -----------------------------------------------------------------------------
struct SGLStateGuard {
    GLint     drawFbo = 0, readFbo = 0;
    GLint     viewport[4] = {};
    GLint     scissorBox[4] = {};
    GLboolean scissorOn = GL_FALSE;
    GLboolean blendOn   = GL_FALSE;
    GLboolean stencilOn = GL_FALSE;
    GLboolean cullOn    = GL_FALSE;
    GLboolean depthOn   = GL_FALSE;
    GLboolean colorMask[4] = {};
    GLint     blendEqRgb = 0, blendEqA = 0;
    GLint     blendSrcRgb = 0, blendDstRgb = 0, blendSrcA = 0, blendDstA = 0;
    GLint     program = 0;
    GLint     vao     = 0;
    GLint     activeTex = 0;
    GLint     tex0 = 0, tex1 = 0;

    SGLStateGuard() {
        glGetIntegerv(GL_DRAW_FRAMEBUFFER_BINDING, &drawFbo);
        glGetIntegerv(GL_READ_FRAMEBUFFER_BINDING, &readFbo);
        glGetIntegerv(GL_VIEWPORT, viewport);
        glGetIntegerv(GL_SCISSOR_BOX, scissorBox);
        scissorOn = glIsEnabled(GL_SCISSOR_TEST);
        blendOn   = glIsEnabled(GL_BLEND);
        stencilOn = glIsEnabled(GL_STENCIL_TEST);
        cullOn    = glIsEnabled(GL_CULL_FACE);
        depthOn   = glIsEnabled(GL_DEPTH_TEST);
        glGetBooleanv(GL_COLOR_WRITEMASK, colorMask);
        glGetIntegerv(GL_BLEND_EQUATION_RGB, &blendEqRgb);
        glGetIntegerv(GL_BLEND_EQUATION_ALPHA, &blendEqA);
        glGetIntegerv(GL_BLEND_SRC_RGB, &blendSrcRgb);
        glGetIntegerv(GL_BLEND_DST_RGB, &blendDstRgb);
        glGetIntegerv(GL_BLEND_SRC_ALPHA, &blendSrcA);
        glGetIntegerv(GL_BLEND_DST_ALPHA, &blendDstA);
        glGetIntegerv(GL_CURRENT_PROGRAM, &program);
        glGetIntegerv(GL_VERTEX_ARRAY_BINDING, &vao);
        glGetIntegerv(GL_ACTIVE_TEXTURE, &activeTex);
        glActiveTexture(GL_TEXTURE0);
        glGetIntegerv(GL_TEXTURE_BINDING_2D, &tex0);
        glActiveTexture(GL_TEXTURE1);
        glGetIntegerv(GL_TEXTURE_BINDING_2D, &tex1);
    }

    ~SGLStateGuard() {
        glBindFramebuffer(GL_DRAW_FRAMEBUFFER, static_cast<GLuint>(drawFbo));
        glBindFramebuffer(GL_READ_FRAMEBUFFER, static_cast<GLuint>(readFbo));
        glViewport(viewport[0], viewport[1], viewport[2], viewport[3]);
        glScissor(scissorBox[0], scissorBox[1], scissorBox[2], scissorBox[3]);
        if (scissorOn) glEnable(GL_SCISSOR_TEST); else glDisable(GL_SCISSOR_TEST);
        if (blendOn)   glEnable(GL_BLEND);        else glDisable(GL_BLEND);
        if (stencilOn) glEnable(GL_STENCIL_TEST); else glDisable(GL_STENCIL_TEST);
        if (cullOn)    glEnable(GL_CULL_FACE);    else glDisable(GL_CULL_FACE);
        if (depthOn)   glEnable(GL_DEPTH_TEST);   else glDisable(GL_DEPTH_TEST);
        glColorMask(colorMask[0], colorMask[1], colorMask[2], colorMask[3]);
        glBlendEquationSeparate(static_cast<GLenum>(blendEqRgb), static_cast<GLenum>(blendEqA));
        glBlendFuncSeparate(blendSrcRgb, blendDstRgb, blendSrcA, blendDstA);
        glUseProgram(static_cast<GLuint>(program));
        glBindVertexArray(static_cast<GLuint>(vao));
        glActiveTexture(GL_TEXTURE0);
        glBindTexture(GL_TEXTURE_2D, static_cast<GLuint>(tex0));
        glActiveTexture(GL_TEXTURE1);
        glBindTexture(GL_TEXTURE_2D, static_cast<GLuint>(tex1));
        glActiveTexture(static_cast<GLenum>(activeTex));
    }
};

// -----------------------------------------------------------------------------
// Custom CRenderPass Element: runs right BEFORE Spotlight's window surface!
// -----------------------------------------------------------------------------
class CSpotlightGlassPassElement : public IPassElement {
  public:
    explicit CSpotlightGlassPassElement(PHLWINDOWREF win, CBox monLocalBox, float monScale)
        : m_win(win), m_monLocalBox(monLocalBox), m_monScale(monScale) {}

    bool needsLiveBlur() override { return false; }
    bool needsPrecomputeBlur() override { return false; }
    bool undiscardable() override { return true; }
    bool disableSimplification() override { return true; }
    const char* passName() override { return "CSpotlightGlassPassElement"; }
    ePassElementType type() override { return EK_CUSTOM; }

    std::optional<CBox> boundingBox() override {
        return m_monLocalBox;
    }

    std::vector<UP<IPassElement>> draw() override {
        if (!g_shm || !g_pHyprRenderer || g_pHyprRenderer->type() != Render::IHyprRenderer::RT_GL)
            return {};

        // Snapshot shared memory fields cleanly
        SpotlightGlassShm st = *g_shm;
        if (st.magic != SPOTLIGHT_SHM_MAGIC || st.active == 0 || st.opacity <= 0.001f)
            return {};
        if (st.canvas_w <= 1.0f || st.canvas_h <= 1.0f || st.glass_w <= 1.0f || st.glass_h <= 1.0f)
            return {};

        auto fb = g_pHyprRenderer->m_renderData.currentFB;
        if (!fb)
            return {};

        auto* glfb = dynamic_cast<Render::GL::CGLFramebuffer*>(fb.get());
        if (!glfb)
            return {};

        int fbW = static_cast<int>(std::lround(fb->m_size.x));
        int fbH = static_cast<int>(std::lround(fb->m_size.y));
        if (fbW <= 0 || fbH <= 0)
            return {};

        // Compute exact Spotlight canvas rectangle in physical framebuffer pixels
        float scale = std::max(m_monScale, 1.0f);
        int rx0  = static_cast<int>(std::lround(m_monLocalBox.x * scale));
        int ry0  = static_cast<int>(std::lround(m_monLocalBox.y * scale));
        int capW = static_cast<int>(std::lround(st.canvas_w * scale));
        int capH = static_cast<int>(std::lround(st.canvas_h * scale));
        if (capW <= 4 || capH <= 4)
            return {};

        // Clamp against framebuffer bounds safely
        if (rx0 >= fbW || ry0 >= fbH || rx0 + capW <= 0 || ry0 + capH <= 0)
            return {};

        SGLStateGuard stateGuard;

        if (!g_gl.ensureInit() || !g_gl.ensureTargets(capW, capH))
            return {};

        glDisable(GL_SCISSOR_TEST);
        glDisable(GL_BLEND);
        glDisable(GL_STENCIL_TEST);
        glDisable(GL_CULL_FACE);
        glDisable(GL_DEPTH_TEST);
        glColorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
        glBlendEquation(GL_FUNC_ADD);
        glBindVertexArray(g_gl.vao);

        // Source texture: sample currentFB's live texture directly (0 copy!), or blit fallback
        GLuint sourceTex = 0;
        float  srcUvOx   = 0.0f, srcUvOy = 0.0f;
        float  srcUvSx   = 1.0f, srcUvSy = 1.0f;
        float  srcUvMinX = 0.001f, srcUvMinY = 0.001f;
        float  srcUvMaxX = 0.999f, srcUvMaxY = 0.999f;
        float  srcInvW   = 1.0f / static_cast<float>(capW);
        float  srcInvH   = 1.0f / static_cast<float>(capH);

        auto fbTex = fb->getTexture();
        if (fbTex && fbTex->m_texID != 0) {
            sourceTex = fbTex->m_texID;
            srcUvOx   = static_cast<float>(rx0) / static_cast<float>(fbW);
            srcUvOy   = static_cast<float>(ry0) / static_cast<float>(fbH);
            srcUvSx   = static_cast<float>(capW) / static_cast<float>(fbW);
            srcUvSy   = static_cast<float>(capH) / static_cast<float>(fbH);
            srcInvW   = 1.0f / static_cast<float>(fbW);
            srcInvH   = 1.0f / static_cast<float>(fbH);
            srcUvMinX = 0.5f * srcInvW;
            srcUvMinY = 0.5f * srcInvH;
            srcUvMaxX = 1.0f - 0.5f * srcInvW;
            srcUvMaxY = 1.0f - 0.5f * srcInvH;
        } else {
            // Fallback: GPU-to-GPU blit from renderbuffer-backed FBO
            int bx0 = std::clamp(rx0, 0, fbW);
            int by0 = std::clamp(ry0, 0, fbH);
            int bx1 = std::clamp(rx0 + capW, 0, fbW);
            int by1 = std::clamp(ry0 + capH, 0, fbH);
            glBindFramebuffer(GL_READ_FRAMEBUFFER, glfb->getFBID());
            glBindFramebuffer(GL_DRAW_FRAMEBUFFER, g_gl.srcFbo);
            glBlitFramebuffer(bx0, by0, bx1, by1, bx0 - rx0, by0 - ry0, bx1 - rx0, by1 - ry0,
                              GL_COLOR_BUFFER_BIT, GL_NEAREST);
            sourceTex = g_gl.srcTex;
        }

        // Compute tight scissor box in canvas pixels around the active glass (+ 48px blur/refraction margin)
        // so idle capsule only blurs ~740x160 instead of the full 1040x660 canvas!
        float margin = 48.0f;
        int sx0 = std::clamp(static_cast<int>(std::floor((st.glass_x - margin) * scale)), 0, capW);
        int sy0 = std::clamp(static_cast<int>(std::floor((st.glass_y - margin) * scale)), 0, capH);
        int sx1 = std::clamp(static_cast<int>(std::ceil((st.glass_x + st.glass_w + margin) * scale)), 0, capW);
        int sy1 = std::clamp(static_cast<int>(std::ceil((st.glass_y + st.glass_h + margin) * scale)), 0, capH);

        glViewport(0, 0, capW, capH);
        glEnable(GL_SCISSOR_TEST);
        glScissor(sx0, sy0, std::max(sx1 - sx0, 1), std::max(sy1 - sy0, 1));

        glUseProgram(g_gl.blurProg);
        glUniform1i(g_gl.uBlurTex, 0);
        glActiveTexture(GL_TEXTURE0);

        float texScale   = std::clamp(static_cast<float>(capW) / 1040.0f, 0.5f, 4.0f);
        float faceSigma  = 6.0f * texScale;
        float faceRadius = std::clamp(std::ceil(faceSigma * 2.5f), 8.0f, 32.0f);

        auto runBlur = [&](GLuint dstFbo, GLuint inTex,
                           float ox, float oy, float sx, float sy,
                           float minX, float minY, float maxX, float maxY,
                           float dx, float dy, float sigma, float radius) {
            glBindFramebuffer(GL_FRAMEBUFFER, dstFbo);
            glBindTexture(GL_TEXTURE_2D, inTex);
            glUniform2f(g_gl.uBlurUvOrigin, ox, oy);
            glUniform2f(g_gl.uBlurUvSize, sx, sy);
            glUniform2f(g_gl.uBlurUvMin, minX, minY);
            glUniform2f(g_gl.uBlurUvMax, maxX, maxY);
            glUniform2f(g_gl.uBlurDir, dx, dy);
            glUniform1f(g_gl.uBlurSigma, sigma);
            glUniform1f(g_gl.uBlurRadius, radius);
            glDrawArrays(GL_TRIANGLES, 0, 3);
        };

        float invCapH = 1.0f / static_cast<float>(capH);
        // Uniform optical glass Gaussian blur across the entire glass sheet (H then V)
        runBlur(g_gl.faceTmpFbo, sourceTex,
                srcUvOx, srcUvOy, srcUvSx, srcUvSy,
                srcUvMinX, srcUvMinY, srcUvMaxX, srcUvMaxY,
                srcInvW, 0.0f, faceSigma, faceRadius);
        runBlur(g_gl.faceBlurFbo, g_gl.faceTmpTex,
                0.0f, 0.0f, 1.0f, 1.0f,
                0.001f, 0.001f, 0.999f, 0.999f,
                0.0f, invCapH, faceSigma, faceRadius);

        // 3. Composite Liquid Glass + shadow directly into Hyprland's live currentFB
        glBindFramebuffer(GL_FRAMEBUFFER, glfb->getFBID());
        glViewport(rx0, ry0, capW, capH);
        glDisable(GL_SCISSOR_TEST);

        glEnable(GL_BLEND);
        glBlendEquation(GL_FUNC_ADD);
        glBlendFunc(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);

        glUseProgram(g_gl.glassProg);
        glActiveTexture(GL_TEXTURE0);
        glBindTexture(GL_TEXTURE_2D, g_gl.faceBlurTex);
        glUniform1i(g_gl.uGlassBlurTex, 0);

        glActiveTexture(GL_TEXTURE1);
        glBindTexture(GL_TEXTURE_2D, g_gl.lipBlurTex);
        glUniform1i(g_gl.uGlassLipTex, 1);

        glUniform2f(g_gl.uGlassCanvasSize, st.canvas_w, st.canvas_h);
        glUniform2f(g_gl.uGlassPos, st.glass_x, st.glass_y);
        glUniform2f(g_gl.uGlassSize, st.glass_w, st.glass_h);
        glUniform1f(g_gl.uGlassRadius, st.radius);
        glUniform1f(g_gl.uGlassOpacity, st.opacity);
        glUniform1f(g_gl.uGlassScale, st.scale);
        glUniform1f(g_gl.uGlassDpiScale, scale);
        glUniform1f(g_gl.uGlassIsLight, st.is_light);
        glUniform4f(g_gl.uGlassTint, st.tint[0], st.tint[1], st.tint[2], st.tint[3]);

        glDrawArrays(GL_TRIANGLES, 0, 3);
        return {};
    }

  private:
    PHLWINDOWREF m_win;
    CBox         m_monLocalBox;
    float        m_monScale = 1.0f;
};

// -----------------------------------------------------------------------------
// Window Decoration attached ONLY to `class == "spotlight-rs"`
// -----------------------------------------------------------------------------
class CSpotlightGlassDeco;
static std::vector<CSpotlightGlassDeco*> g_decos;

class CSpotlightGlassDeco : public IHyprWindowDecoration {
  public:
    explicit CSpotlightGlassDeco(PHLWINDOW pWindow)
        : IHyprWindowDecoration(pWindow), m_pWindow(pWindow) {
        g_decos.push_back(this);
    }

    ~CSpotlightGlassDeco() override {
        std::erase(g_decos, this);
    }

    SDecorationPositioningInfo getPositioningInfo() override {
        SDecorationPositioningInfo info;
        info.policy   = DECORATION_POSITION_ABSOLUTE;
        info.edges    = 0;
        info.priority = 10;
        info.reserved = false;
        return info;
    }

    void onPositioningReply(const SDecorationPositioningReply&) override {}

    eDecorationType getDecorationType() override {
        return DECORATION_CUSTOM;
    }

    eDecorationLayer getDecorationLayer() override {
        return DECORATION_LAYER_UNDER;
    }

    uint64_t getDecorationFlags() override {
        return DECORATION_NON_SOLID;
    }

    std::string getDisplayName() override {
        return "SpotlightLiquidGlass";
    }

    void updateWindow(PHLWINDOW) override {}
    void damageEntire() override {}

    void draw(PHLMONITOR pMonitor, float const&) override {
        if (g_unloading.load(std::memory_order_acquire))
            return;
        auto win = m_pWindow.lock();
        if (!win || !pMonitor || !win->m_isMapped || !g_pHyprRenderer)
            return;

        CBox box = win->geometricBox(Desktop::View::IGeometric::GEOMETRIC_CURRENT);
        CBox monLocal = {
            box.x - pMonitor->m_position.x,
            box.y - pMonitor->m_position.y,
            box.width,
            box.height,
        };
        g_pHyprRenderer->addPassElement(
            makeUnique<CSpotlightGlassPassElement>(m_pWindow, monLocal, pMonitor->m_scale));
    }

    PHLWINDOWREF window() const { return m_pWindow; }

  private:
    PHLWINDOWREF m_pWindow;
};

// -----------------------------------------------------------------------------
// Event Listeners
// -----------------------------------------------------------------------------
static CHyprSignalListener g_winOpenListener;
static CHyprSignalListener g_winClassListener;
static CHyprSignalListener g_renderPreListener;

static void attachIfSpotlight(PHLWINDOW pWindow) {
    if (!pWindow)
        return;
    if (pWindow->m_class != "spotlight-rs" && pWindow->m_initialClass != "spotlight-rs")
        return;
    for (auto* d : g_decos) {
        if (d->window().lock() == pWindow)
            return;
    }
    HyprlandAPI::addWindowDecoration(g_pHandle, pWindow, makeUnique<CSpotlightGlassDeco>(pWindow));
}

// -----------------------------------------------------------------------------
// Plugin Entrypoints
// -----------------------------------------------------------------------------
// Force GCC to emit the inline Hyprland ABI hash symbol in .dynsym for dlsym()
[[gnu::used]] static const char* (*const g_keepClientHashSym)() = &__hyprland_api_get_client_hash;

APICALL EXPORT std::string PLUGIN_API_VERSION() {
    return HYPRLAND_API_VERSION;
}

APICALL EXPORT PLUGIN_DESCRIPTION_INFO PLUGIN_INIT(HANDLE handle) {
    g_unloading.store(false, std::memory_order_release);
    g_pHandle = handle;
    initShm();

    // Attach to any already-open Spotlight window
    if (Desktop::windowState()) {
        for (const auto& w : Desktop::windowState()->windows()) {
            attachIfSpotlight(w);
        }
    }

    // Attach automatically whenever Spotlight maps or updates class
    g_winOpenListener = Event::bus()->m_events.window.open.listen([](PHLWINDOW pWindow) {
        attachIfSpotlight(pWindow);
    });
    g_winClassListener = Event::bus()->m_events.window.class_.listen([](PHLWINDOW pWindow) {
        attachIfSpotlight(pWindow);
    });

    // Whenever anything on Spotlight's monitor changes while Spotlight is open,
    // expand damage to cover the full glass box + blur margin so currentFB always
    // holds a 100% clean, fresh background right behind Spotlight (zero ghosting!).
    g_renderPreListener = Event::bus()->m_events.render.pre.listen([](PHLMONITOR pMonitor) {
        if (!pMonitor || !g_pHyprRenderer || !g_shm || g_decos.empty())
            return;
        if (!pMonitor->m_damage.hasChanged())
            return;
        SpotlightGlassShm st = *g_shm;
        if (st.magic != SPOTLIGHT_SHM_MAGIC || st.active == 0 || st.opacity <= 0.001f)
            return;

        for (auto* d : g_decos) {
            auto win = d->window().lock();
            if (!win || !win->m_isMapped)
                continue;
            if (win->m_monitor.lock() != pMonitor)
                continue;
            CBox wbox = win->geometricBox(Desktop::View::IGeometric::GEOMETRIC_CURRENT);
            double pad = 56.0;
            CBox glassGlobal = {
                wbox.x + static_cast<double>(st.glass_x) - pad,
                wbox.y + static_cast<double>(st.glass_y) - pad,
                static_cast<double>(st.glass_w) + pad * 2.0,
                static_cast<double>(st.glass_h) + pad * 2.0 + 36.0, // include drop shadow below
            };
            g_pHyprRenderer->damageBox(glassGlobal, true);
        }
    });

    return {
        "spotlight-glass",
        "Real-time 240 Hz compositor-native Liquid Glass for Spotlight",
        "dj",
        "0.1.0",
    };
}

APICALL EXPORT void PLUGIN_EXIT() {
    g_unloading.store(true, std::memory_order_release);
    g_winOpenListener.reset();
    g_winClassListener.reset();
    g_renderPreListener.reset();

    auto decosCopy = g_decos;
    for (auto* d : decosCopy) {
        HyprlandAPI::removeWindowDecoration(g_pHandle, d);
    }
    g_decos.clear();

    // Purge any custom pass elements retained from the previous frame in CRenderPass
    // BEFORE dlclose() unmaps our vtable/destructor (prevents SIGSEGV in CRenderPass::clear).
    if (g_pHyprRenderer) {
        g_pHyprRenderer->m_renderPass.removeAllOfType("CSpotlightGlassPassElement");
        auto& curPass = g_pHyprRenderer->currentPass();
        if (&curPass != &g_pHyprRenderer->m_renderPass)
            curPass.removeAllOfType("CSpotlightGlassPassElement");
    }

    if (Render::GL::g_pHyprOpenGL) {
        Render::GL::g_pHyprOpenGL->makeEGLCurrent();
        g_gl.destroy();
    }

    closeShm();
}
