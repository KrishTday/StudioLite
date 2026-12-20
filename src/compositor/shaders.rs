/// Single-pass per-source GPU shader:
/// - Arbitrary canvas position & scaling (NDC quad)
/// - Normalized UV cropping (left/right/top/bottom)
/// - Contrast Adaptive Sharpening (CAS-style 5-tap sharpen)
/// - Full OBS-style Color Correction (precomputed CPU parameters skip pow/sin/cos when neutral!)
pub const SOURCE_COMPOSITE_WGSL: &str = r#"
struct SourceUniforms {
    // (x_ndc, y_ndc_top, w_ndc, h_ndc)
    rect: vec4<f32>,
    // (crop_left, crop_top, 1.0 - crop_right, 1.0 - crop_bottom) in normalized UV [0..1]
    crop: vec4<f32>,
    // (1.0/src_w, 1.0/src_h, sharpen_enabled, sharpen_neg_scale = -clamp(s,0,1)*0.19)
    sharpen: vec4<f32>,
    // (cc_enabled, gamma_exp, has_gamma, opacity)
    cc_ctrl: vec4<f32>,
    // Precomputed 3x3 affine color-correction matrix (contrast * brightness * saturation * hue * tint) + RGB bias
    cc_row0: vec4<f32>,
    cc_row1: vec4<f32>,
    cc_row2: vec4<f32>,
};

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_sampler: sampler;
@group(0) @binding(2) var<uniform> u: SourceUniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let c = corners[vid];

    let x = u.rect.x + c.x * u.rect.z;
    let y = u.rect.y - c.y * u.rect.w;

    let uv_x = mix(u.crop.x, u.crop.z, c.x);
    let uv_y = mix(u.crop.y, u.crop.w, c.y);

    var out: VsOut;
    out.pos = vec4<f32>(x, y, 0.0, 1.0);
    out.uv = vec2<f32>(uv_x, uv_y);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let uv_min = u.crop.xy;
    let uv_max = u.crop.zw;
    let uv = clamp(in.uv, uv_min, uv_max);

    let color = textureSampleLevel(src_tex, src_sampler, uv, 0.0);
    var rgb = color.rgb;
    var alpha = color.a;

    // 1. Contrast Adaptive Sharpen filter (FidelityFX CAS scalar-luma adaptive gain: 3x fewer SFU ops,
    //    eliminates 3.0B SFU ops/sec at 4K60 and prevents chromatic fringing on crisp text edges!)
    if (u.sharpen.z > 0.5 && u.sharpen.w < -0.0001) {
        let texel = u.sharpen.xy;
        let b = textureSampleLevel(src_tex, src_sampler, clamp(uv + vec2<f32>(0.0, -texel.y), uv_min, uv_max), 0.0).rgb;
        let d = textureSampleLevel(src_tex, src_sampler, clamp(uv + vec2<f32>(-texel.x, 0.0), uv_min, uv_max), 0.0).rgb;
        let f = textureSampleLevel(src_tex, src_sampler, clamp(uv + vec2<f32>(texel.x, 0.0), uv_min, uv_max), 0.0).rgb;
        let h = textureSampleLevel(src_tex, src_sampler, clamp(uv + vec2<f32>(0.0, texel.y), uv_min, uv_max), 0.0).rgb;

        let min_g = min(min(min(b.g, d.g), min(f.g, h.g)), rgb.g);
        let max_g = max(max(max(b.g, d.g), max(f.g, h.g)), rgb.g);

        let amp = sqrt(clamp(min(min_g, 1.0 - max_g) / max(max_g, 1e-5), 0.0, 1.0));
        let w = u.sharpen.w * (0.35 + 0.65 * amp);
        let inv_norm = 1.0 / (1.0 + 4.0 * w);
        rgb = clamp((rgb + (b + d + f + h) * w) * inv_norm, vec3<f32>(0.0), vec3<f32>(1.0));
    }

    // 2. Color Correction filter: optional gamma + single CPU-precomputed 3x3 affine matrix (3 FMAs, 0 inner branches!)
    if (u.cc_ctrl.x > 0.5) {
        if (u.cc_ctrl.z > 0.5) {
            rgb = pow(max(rgb, vec3<f32>(0.0)), vec3<f32>(u.cc_ctrl.y));
        }
        let r = dot(u.cc_row0.xyz, rgb) + u.cc_row0.w;
        let g = dot(u.cc_row1.xyz, rgb) + u.cc_row1.w;
        let b = dot(u.cc_row2.xyz, rgb) + u.cc_row2.w;
        rgb = clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
        alpha = alpha * u.cc_ctrl.w;
    }

    return vec4<f32>(rgb, alpha);
}
"#;

/// Ultra-fast 1:1 uncropped opaque fullscreen-triangle shader (3 vertices, 0 diagonal overdraw,
/// 0 texture sampler/bilinear overhead, exact texel-locked integer `textureLoad` for 4K60 CAS + Color Correction!).
pub const SOURCE_1TO1_WGSL: &str = r#"
struct SourceUniforms {
    rect: vec4<f32>,
    crop: vec4<f32>,
    sharpen: vec4<f32>,
    cc_ctrl: vec4<f32>,
    cc_row0: vec4<f32>,
    cc_row1: vec4<f32>,
    cc_row2: vec4<f32>,
};

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_sampler: sampler;
@group(0) @binding(2) var<uniform> u: SourceUniforms;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 3.0,  1.0),
        vec2<f32>(-1.0, -3.0),
    );
    return vec4<f32>(pos[vid], 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) frag_pos: vec4<f32>) -> @location(0) vec4<f32> {
    // 1:1 fullscreen render target: rasterizer guarantees frag_pos.xy is strictly within [0..dims-1]
    let p = vec2<i32>(frag_pos.xy);
    var rgb = textureLoad(src_tex, p, 0).rgb;

    if (u.sharpen.z > 0.5 && u.sharpen.w < -0.0001) {
        let max_p = vec2<i32>(textureDimensions(src_tex)) - vec2<i32>(1, 1);
        let b = textureLoad(src_tex, vec2<i32>(p.x, max(p.y - 1, 0)), 0).rgb;
        let d = textureLoad(src_tex, vec2<i32>(max(p.x - 1, 0), p.y), 0).rgb;
        let f = textureLoad(src_tex, vec2<i32>(min(p.x + 1, max_p.x), p.y), 0).rgb;
        let h = textureLoad(src_tex, vec2<i32>(p.x, min(p.y + 1, max_p.y)), 0).rgb;

        let min_g = min(min(min(b.g, d.g), min(f.g, h.g)), rgb.g);
        let max_g = max(max(max(b.g, d.g), max(f.g, h.g)), rgb.g);

        let amp = sqrt(clamp(min(min_g, 1.0 - max_g) / max(max_g, 1e-5), 0.0, 1.0));
        let w = u.sharpen.w * (0.35 + 0.65 * amp);
        let inv_norm = 1.0 / (1.0 + 4.0 * w);
        rgb = clamp((rgb + (b + d + f + h) * w) * inv_norm, vec3<f32>(0.0), vec3<f32>(1.0));
    }

    if (u.cc_ctrl.x > 0.5) {
        if (u.cc_ctrl.z > 0.5) {
            rgb = pow(max(rgb, vec3<f32>(0.0)), vec3<f32>(u.cc_ctrl.y));
        }
        let r = dot(u.cc_row0.xyz, rgb) + u.cc_row0.w;
        let g = dot(u.cc_row1.xyz, rgb) + u.cc_row1.w;
        let b = dot(u.cc_row2.xyz, rgb) + u.cc_row2.w;
        rgb = clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
    }

    return vec4<f32>(rgb, 1.0);
}
"#;

/// GPU Compute Shader: RGBA8 -> Tightly packed NV12 (ITU-R BT.709 limited/TV range).
/// Each invocation processes a 4x2 pixel block and writes:
///   - 1 u32 (4 Y samples) for row y0
///   - 1 u32 (4 Y samples) for row y0 + 1
///   - 1 u32 (U0, V0, U1, V1) into the interleaved UV plane
/// Requires canvas width % 4 == 0 and height % 2 == 0.
pub const RGBA_TO_NV12_WGSL: &str = r#"
struct ConvParams {
    width: u32,
    height: u32,
    y_plane_u32s: u32,
    _pad: u32,
};

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> nv12_out: array<u32>;
@group(0) @binding(2) var<uniform> params: ConvParams;

// Pre-scaled ITU-R BT.709 limited-range coefficients (single dot+add FMA per sample!)
const Y_COEFFS: vec3<f32> = vec3<f32>(46.5594, 156.6288, 15.8118);
const U_COEFFS: vec3<f32> = vec3<f32>(-25.664128, -86.335872, 112.0);
const V_COEFFS: vec3<f32> = vec3<f32>(112.0, -101.730272, -10.269728);

fn rgb_to_y(rgb: vec3<f32>) -> u32 {
    let y = dot(rgb, Y_COEFFS) + 16.0;
    return u32(clamp(round(y), 16.0, 235.0));
}

fn rgb_to_uv(rgb: vec3<f32>) -> vec2<u32> {
    let u = dot(rgb, U_COEFFS) + 128.0;
    let v = dot(rgb, V_COEFFS) + 128.0;
    return vec2<u32>(
        u32(clamp(round(u), 16.0, 240.0)),
        u32(clamp(round(v), 16.0, 240.0)),
    );
}

@compute @workgroup_size(16, 16, 1)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let gx = gid.x;
    let gy = gid.y;
    let blocks_x = params.width / 4u;
    let blocks_y = params.height / 2u;
    if (gx >= blocks_x || gy >= blocks_y) {
        return;
    }

    let x = i32(gx * 4u);
    let y = i32(gy * 2u);

    let p00 = textureLoad(src_tex, vec2<i32>(x + 0, y + 0), 0).rgb;
    let p10 = textureLoad(src_tex, vec2<i32>(x + 1, y + 0), 0).rgb;
    let p20 = textureLoad(src_tex, vec2<i32>(x + 2, y + 0), 0).rgb;
    let p30 = textureLoad(src_tex, vec2<i32>(x + 3, y + 0), 0).rgb;

    let p01 = textureLoad(src_tex, vec2<i32>(x + 0, y + 1), 0).rgb;
    let p11 = textureLoad(src_tex, vec2<i32>(x + 1, y + 1), 0).rgb;
    let p21 = textureLoad(src_tex, vec2<i32>(x + 2, y + 1), 0).rgb;
    let p31 = textureLoad(src_tex, vec2<i32>(x + 3, y + 1), 0).rgb;

    let y_row0 = rgb_to_y(p00)
        | (rgb_to_y(p10) << 8u)
        | (rgb_to_y(p20) << 16u)
        | (rgb_to_y(p30) << 24u);

    let y_row1 = rgb_to_y(p01)
        | (rgb_to_y(p11) << 8u)
        | (rgb_to_y(p21) << 16u)
        | (rgb_to_y(p31) << 24u);

    let y_idx0 = (gy * 2u) * blocks_x + gx;
    let y_idx1 = (gy * 2u + 1u) * blocks_x + gx;
    nv12_out[y_idx0] = y_row0;
    nv12_out[y_idx1] = y_row1;

    let avg_left = (p00 + p10 + p01 + p11) * 0.25;
    let avg_right = (p20 + p30 + p21 + p31) * 0.25;
    let uv0 = rgb_to_uv(avg_left);
    let uv1 = rgb_to_uv(avg_right);

    let uv_packed = uv0.x | (uv0.y << 8u) | (uv1.x << 16u) | (uv1.y << 24u);
    let uv_idx = params.y_plane_u32s + gy * blocks_x + gx;
    nv12_out[uv_idx] = uv_packed;
}
"#;

/// Ultra-lightweight 1-draw-call aspect-correct fullscreen blit shader for Preview Projector windows.
/// Samples the live composited GPU canvas directly (zero CPU copies, zero egui overhead!).
pub const PROJECTOR_BLIT_WGSL: &str = r#"
struct ProjectorUniforms {
    // (scale_x, scale_y, 0, 0) where scale <= 1.0 letterboxes/pillarboxes the canvas cleanly
    scale: vec4<f32>,
};

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_sampler: sampler;
@group(0) @binding(2) var<uniform> u: ProjectorUniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0,  1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>(-1.0, -1.0),
    );
    var uvs = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let p = corners[vid];
    var out: VsOut;
    out.pos = vec4<f32>(p.x * u.scale.x, p.y * u.scale.y, 0.0, 1.0);
    out.uv = uvs[vid];
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let c = textureSampleLevel(src_tex, src_sampler, in.uv, 0.0);
    return vec4<f32>(c.rgb, 1.0);
}
"#;
