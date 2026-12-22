#version 450
// AMD FidelityFX Super Resolution 1.0 — [RCAS] Robust Contrast Adaptive
// Sharpening. Faithful GLSL port of FsrRcasF() (non-packed 32-bit path) and
// FsrRcasCon() from GPUOpen-Effects/FidelityFX-FSR, ffx-fsr/ffx_fsr1.h
// v1.20210629. MIT license, Copyright (c) 2021 Advanced Micro Devices, Inc.
//
// Applied after EASU, at destination resolution. gl_FragCoord.xy is the
// destination pixel; taps are exact texel fetches (AMD's FsrRcasLoadF is
// imageLoad), clamped to the image bounds. FSR_RCAS_DENOISE is off (AMD's
// default; the header recommends applying film grain after RCAS instead).
// Alpha passes through from the center tap (AMD's FSR_RCAS_PASSTHROUGH_ALPHA).
//
// NOTE on the interface: naga's GLSL frontend (the repo's glsl_to_spirv) cannot
// parse a combined `uniform sampler2D`, so the combined image sampler is
// declared the way the rest of this renderer declares them: a texture2D and a
// sampler on separate bindings, combined at each use site with
// sampler2D(src_tex, src_samp). The Vulkan side must therefore bind a
// SAMPLED_IMAGE at binding 0 and a SAMPLER at binding 1 instead of one
// COMBINED_IMAGE_SAMPLER. (RCAS only texelFetches, so the sampler is not
// actually used for filtering here.)
//
// Sharpness mapping: pc.sharpness is 0..1 and maps linearly onto AMD's
// internal constant con.x = exp2(-stops), i.e. stops = -log2(sharpness):
//   1.0 -> 0 stops, AMD's maximum sharpness (con.x = 1)
//   0.5 -> 1 stop (con.x = 0.5)
//   0.0 -> con.x = 0: the lobe vanishes and the pass is an exact pass-through.

layout(set = 0, binding = 0) uniform texture2D src_tex;
layout(set = 0, binding = 1) uniform sampler src_samp;
layout(push_constant) uniform PC { vec2 dst_size; float sharpness; float pad; } pc;
layout(location = 0) out vec4 out_color;

// FsrRcasLoadF: exact texel fetch, clamped to the image bounds.
vec4 rcas_load(ivec2 p) {
    p = min(max(p, ivec2(0)), ivec2(pc.dst_size) - ivec2(1));
    return texelFetch(sampler2D(src_tex, src_samp), p, 0);
}

// Reciprocal guarded against a zero denominator. AMD uses the exact ARcpF1
// (1.0/a) for these limiters; the guard only changes degenerate 0/0 cases
// (an all-black or all-white neighbourhood), where AMD relies on the GPU's
// NaN handling and this port deterministically yields 0.
float rcas_rcp(float x) {
    return x != 0.0 ? 1.0 / x : 0.0;
}

void main() {
    ivec2 sp = ivec2(gl_FragCoord.xy);
    // Algorithm uses minimal 3x3 pixel neighborhood:
    //    b
    //  d e f
    //    h
    vec4 b = rcas_load(sp + ivec2( 0, -1));
    vec4 d = rcas_load(sp + ivec2(-1,  0));
    vec4 e = rcas_load(sp);
    vec4 f = rcas_load(sp + ivec2( 1,  0));
    vec4 h = rcas_load(sp + ivec2( 0,  1));

    // Min and max of the ring (b, d, f, h — not e), per channel, on RGB as AMD.
    vec3 mn4 = min(min(min(b.rgb, d.rgb), f.rgb), h.rgb);
    vec3 mx4 = max(max(max(b.rgb, d.rgb), f.rgb), h.rgb);

    // Limiters, these need to be high precision RCPs (AMD: exact ARcpF1).
    // peakC = (1.0, -4.0).
    vec3 e3 = e.rgb;
    vec3 hitMin = min(mn4, e3) * vec3(
        rcas_rcp(4.0 * mx4.r), rcas_rcp(4.0 * mx4.g), rcas_rcp(4.0 * mx4.b));
    vec3 hitMax = (vec3(1.0) - max(mx4, e3)) * vec3(
        rcas_rcp(4.0 * mn4.r - 4.0), rcas_rcp(4.0 * mn4.g - 4.0), rcas_rcp(4.0 * mn4.b - 4.0));
    vec3 lobe3 = max(-hitMin, hitMax);
    // FSR_RCAS_LIMIT = 0.25 - 1/16 = 0.1875: the limit of providing
    // unnatural results for sharpening. AMD takes the max over RGB.
    float lobeMax = max(max(lobe3.r, lobe3.g), lobe3.b);
    float lobe = max(-0.1875, min(lobeMax, 0.0)) * clamp(pc.sharpness, 0.0, 1.0);

    // Resolve, which needs the medium precision rcp approximation to avoid
    // visible tonality changes (AMD: APrxMedRcpF1; this port uses the exact
    // reciprocal, which is more accurate). 4.0*lobe + 1.0 >= 0.25 > 0.
    float rcpL = 1.0 / (4.0 * lobe + 1.0);
    vec3 pix = (lobe * b.rgb + lobe * d.rgb + lobe * h.rgb + lobe * f.rgb + e.rgb) * rcpL;

    // Alpha passes through from the center tap, unsharpened.
    out_color = vec4(pix, e.a);
}
