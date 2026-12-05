// Kinora video shader: NV12 / I420 / P010 / I010 / RGBA8 -> RGB with letterboxing and optional
// Catmull-Rom (bicubic) luma/RGB scaling. Draws a single quad (triangle strip, 4 vertices)
// covering only the aspect-correct video rectangle inside the viewport.

struct Params {
    dest: vec4<f32>,   // x0, y0, x1, y1 as fractions of the viewport (origin top-left)
    tex: vec4<f32>,    // width, height, 1/width, 1/height of plane 0 in texels
    yuv: vec4<f32>,    // y_offset, y_scale, chroma_offset, chroma_scale
    coef: vec4<f32>,   // Cr->R, Cb->G, Cr->G, Cb->B
    view: vec4<f32>,   // viewport width, height in pixels, corner radius in pixels, _
    flags: vec4<u32>,  // mode (0 NV12, 1 I420, 2 RGBA, 3 P010, 4 I010), mirror, _, _
}

override rounded = false;
override cubic = false;
override srgb_target = false;

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var t0: texture_2d<f32>;
@group(0) @binding(3) var t1: texture_2d<f32>;
@group(0) @binding(4) var t2: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> VsOut {
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let xy = mix(p.dest.xy, p.dest.zw, corner);
    var o: VsOut;
    o.pos = vec4<f32>(xy.x * 2.0 - 1.0, 1.0 - xy.y * 2.0, 0.0, 1.0);
    // flags.y = 1 mirrors the picture horizontally (self-view tiles).
    o.uv = vec2<f32>(select(corner.x, 1.0 - corner.x, p.flags.y == 1u), corner.y);
    return o;
}

fn tap(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(t0, samp, uv, 0.0);
}

// Catmull-Rom using 9 bilinear taps.
fn catmull_rom(uv: vec2<f32>) -> vec4<f32> {
    let size = p.tex.xy;
    let pos = uv * size;
    let c = floor(pos - 0.5) + 0.5;
    let f = pos - c;
    let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    let w3 = f * f * (-0.5 + 0.5 * f);
    let w12 = w1 + w2;
    let t0c = (c - 1.0) * p.tex.zw;
    let t3c = (c + 2.0) * p.tex.zw;
    let t12 = (c + w2 / w12) * p.tex.zw;
    var r = vec4<f32>(0.0);
    r += tap(vec2<f32>(t0c.x, t0c.y)) * (w0.x * w0.y);
    r += tap(vec2<f32>(t12.x, t0c.y)) * (w12.x * w0.y);
    r += tap(vec2<f32>(t3c.x, t0c.y)) * (w3.x * w0.y);
    r += tap(vec2<f32>(t0c.x, t12.y)) * (w0.x * w12.y);
    r += tap(vec2<f32>(t12.x, t12.y)) * (w12.x * w12.y);
    r += tap(vec2<f32>(t3c.x, t12.y)) * (w3.x * w12.y);
    r += tap(vec2<f32>(t0c.x, t3c.y)) * (w0.x * w3.y);
    r += tap(vec2<f32>(t12.x, t3c.y)) * (w12.x * w3.y);
    r += tap(vec2<f32>(t3c.x, t3c.y)) * (w3.x * w3.y);
    return r;
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

// Coverage of the rounded viewport rectangle (anti-aliased), for PiP-style rounded windows.
fn corner_alpha(uv: vec2<f32>) -> f32 {
    let r = p.view.z;
    let vp = mix(p.dest.xy, p.dest.zw, uv) * p.view.xy;
    let half = p.view.xy * 0.5;
    let q = abs(vp - half) - (half - vec2<f32>(r));
    let d = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
    return clamp(0.5 - d, 0.0, 1.0);
}

fn finish(rgb: vec3<f32>, uv: vec2<f32>) -> vec4<f32> {
    var c = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    if srgb_target {
        c = srgb_to_linear(c);
    }
    if rounded {
        let a = corner_alpha(uv);
        return vec4<f32>(c * a, a); // premultiplied
    }
    return vec4<f32>(c, 1.0);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    var s: vec4<f32>;
    if cubic {
        s = catmull_rom(in.uv);
    } else {
        s = tap(in.uv);
    }
    let mode = p.flags.x;
    if mode == 2u {
        return finish(s.rgb, in.uv);
    }
    let c = textureSampleLevel(t1, samp, in.uv, 0.0);
    var y: f32;
    var cb: f32;
    var cr: f32;
    if mode == 0u {
        y = s.r;
        cb = c.r;
        cr = c.g;
    } else if mode == 1u {
        y = s.r;
        cb = c.r;
        cr = textureSampleLevel(t2, samp, in.uv, 0.0).r;
    } else if mode == 4u {
        // I010 uses low-aligned words. Reconstruct the word from normalized bytes
        // and match the YUV offsets defined in 8-bit units (one code is four counts).
        let v = textureSampleLevel(t2, samp, in.uv, 0.0);
        y = (s.r + s.g * 256.0) * 0.25;
        cb = (c.r + c.g * 256.0) * 0.25;
        cr = (v.r + v.g * 256.0) * 0.25;
    } else {
        // P010: little-endian 16-bit words with 10 significant high bits.
        // Plane 0 is sampled as Rg8 (r = low byte, g = high byte); chroma as Rgba8 (U lo, U hi, V lo, V hi).
        y = s.g + s.r / 256.0;
        cb = c.g + c.r / 256.0;
        cr = c.a + c.b / 256.0;
    }
    let yy = (y - p.yuv.x) * p.yuv.y;
    let u = (cb - p.yuv.z) * p.yuv.w;
    let v = (cr - p.yuv.z) * p.yuv.w;
    let rgb = vec3<f32>(
        yy + p.coef.x * v,
        yy - p.coef.y * u - p.coef.z * v,
        yy + p.coef.w * u,
    );
    return finish(rgb, in.uv);
}
