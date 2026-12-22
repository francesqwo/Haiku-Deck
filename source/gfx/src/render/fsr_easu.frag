#version 450
// AMD FidelityFX Super Resolution 1.0 — [EASU] Edge Adaptive Spatial Upsampling.
// Faithful GLSL port of FsrEasuF() (non-packed 32-bit path) and FsrEasuCon()
// from GPUOpen-Effects/FidelityFX-FSR, ffx-fsr/ffx_fsr1.h v1.20210629.
// MIT license, Copyright (c) 2021 Advanced Micro Devices, Inc.
//
// gl_FragCoord.xy is the DESTINATION pixel; it is mapped into source space
// with AMD's constants for inputViewport == inputSize == src_size and
// outputSize == dst_size (no dynamic-resolution offset):
//   con0.xy = src_size / dst_size
//   con0.zw = 0.5 * src_size / dst_size - 0.5
// AMD fetches the 12 taps with textureGather (exact, unfiltered texels); this
// port samples each tap at its texel center with the LINEAR sampler, which
// returns the exact texel value, and clamps the integer tap position to the
// source bounds (the sampler is CLAMP_TO_EDGE as well).
//
// NOTE on the interface: naga's GLSL frontend (the repo's glsl_to_spirv) cannot
// parse a combined `uniform sampler2D`, so the combined image sampler is
// declared the way the rest of this renderer declares them: a texture2D and a
// sampler on separate bindings, combined at each use site with
// sampler2D(src_tex, src_samp). The Vulkan side must therefore bind a
// SAMPLED_IMAGE at binding 0 and a SAMPLER (LINEAR, CLAMP_TO_EDGE) at
// binding 1 instead of one COMBINED_IMAGE_SAMPLER.

layout(set = 0, binding = 0) uniform texture2D src_tex;
layout(set = 0, binding = 1) uniform sampler src_samp;
layout(push_constant) uniform PC { vec2 src_size; vec2 dst_size; } pc;
layout(location = 0) out vec4 out_color;

// One source texel, clamped to the source bounds.
vec4 easu_tap(ivec2 p) {
    p = min(max(p, ivec2(0)), ivec2(pc.src_size) - ivec2(1));
    return texture(sampler2D(src_tex, src_samp), (vec2(p) + vec2(0.5)) / pc.src_size);
}

// Simplest multi-channel approximate luma possible (luma times 2), as AMD:
// B*0.5 + (R*0.5 + G).
float easu_luma(vec3 c) {
    return c.b * 0.5 + (c.r * 0.5 + c.g);
}

// FsrEasuSetF: accumulate gradient direction and length for one bilinear
// corner. w is that corner's bilinear weight; lA..lE are the cross of luma
// values around the corner's nearest tap:
//    lA
// lB lC lD
//    lE
// AMD uses APrxLoRcpF1 (a bit-hack reciprocal) for lenX/lenY; this port uses
// the exact reciprocal, guarded against a zero denominator (flat
// neighbourhood). AMD's approximation returns a huge finite value for 0,
// which makes abs(dirX)*rcp == 0; the guard reproduces that exactly while
// an unguarded 1.0/0 would produce inf and 0*inf == NaN.
void easu_set(inout vec2 dir, inout float len, float w,
              float lA, float lB, float lC, float lD, float lE) {
    float dc = lD - lC;
    float cb = lC - lB;
    float lenX = max(abs(dc), abs(cb));
    lenX = lenX > 0.0 ? 1.0 / lenX : 0.0;
    float dirX = lD - lB;
    dir.x += dirX * w;
    lenX = clamp(abs(dirX) * lenX, 0.0, 1.0);
    lenX *= lenX;
    len += lenX * w;
    float ec = lE - lC;
    float ca = lC - lA;
    float lenY = max(abs(ec), abs(ca));
    lenY = lenY > 0.0 ? 1.0 / lenY : 0.0;
    float dirY = lE - lA;
    dir.y += dirY * w;
    lenY = clamp(abs(dirY) * lenY, 0.0, 1.0);
    lenY *= lenY;
    len += lenY * w;
}

// FsrEasuTapF: accumulate one tap with the directional quadratic weight
// (approximation of lanczos2 without sin()/rcp()/sqrt()).
void easu_accum(inout vec4 aC, inout float aW, vec2 off, vec2 dir, vec2 len2,
                float lob, float clp, vec4 c) {
    // Rotate offset by direction.
    vec2 v;
    v.x = (off.x * dir.x) + (off.y * dir.y);
    v.y = (off.x * (-dir.y)) + (off.y * dir.x);
    // Anisotropy.
    v *= len2;
    // Distance^2, limited to the window (at corners 2 taps can be outside).
    float d2 = v.x * v.x + v.y * v.y;
    d2 = min(d2, clp);
    float wB = (2.0 / 5.0) * d2 + (-1.0);
    float wA = lob * d2 + (-1.0);
    wB *= wB;
    wA *= wA;
    wB = (25.0 / 16.0) * wB + (-(25.0 / 16.0 - 1.0));
    float w = wB * wA;
    aC += c * w;
    aW += w;
}

void main() {
    // Position of 'f' in source space (AMD: pp = ip*con0.xy + con0.zw with
    // ip the integer output pixel; gl_FragCoord.xy is the pixel center, so
    // floor() recovers ip).
    vec2 con0xy = pc.src_size / pc.dst_size;
    vec2 con0zw = 0.5 * con0xy - 0.5;
    vec2 pp = floor(gl_FragCoord.xy) * con0xy + con0zw;
    vec2 fp = floor(pp);
    pp -= fp;
    ivec2 ip = ivec2(fp);

    // 12-tap kernel, offsets relative to fp:
    //    b c
    //  e f g h
    //  i j k l
    //    n o
    vec4 b = easu_tap(ip + ivec2( 0, -1));
    vec4 c = easu_tap(ip + ivec2( 1, -1));
    vec4 e = easu_tap(ip + ivec2(-1,  0));
    vec4 f = easu_tap(ip + ivec2( 0,  0));
    vec4 g = easu_tap(ip + ivec2( 1,  0));
    vec4 h = easu_tap(ip + ivec2( 2,  0));
    vec4 i = easu_tap(ip + ivec2(-1,  1));
    vec4 j = easu_tap(ip + ivec2( 0,  1));
    vec4 k = easu_tap(ip + ivec2( 1,  1));
    vec4 l = easu_tap(ip + ivec2( 2,  1));
    vec4 n = easu_tap(ip + ivec2( 0,  2));
    vec4 o = easu_tap(ip + ivec2( 1,  2));

    float bL = easu_luma(b.rgb);
    float cL = easu_luma(c.rgb);
    float eL = easu_luma(e.rgb);
    float fL = easu_luma(f.rgb);
    float gL = easu_luma(g.rgb);
    float hL = easu_luma(h.rgb);
    float iL = easu_luma(i.rgb);
    float jL = easu_luma(j.rgb);
    float kL = easu_luma(k.rgb);
    float lL = easu_luma(l.rgb);
    float nL = easu_luma(n.rgb);
    float oL = easu_luma(o.rgb);

    // Accumulate direction and length, bilinear-weighted over the 4 corners
    // (AMD's biS/biT/biU/biV calls).
    vec2 dir = vec2(0.0);
    float len = 0.0;
    easu_set(dir, len, (1.0 - pp.x) * (1.0 - pp.y), bL, eL, fL, gL, jL);
    easu_set(dir, len, pp.x * (1.0 - pp.y), cL, fL, gL, hL, kL);
    easu_set(dir, len, (1.0 - pp.x) * pp.y, fL, iL, jL, kL, nL);
    easu_set(dir, len, pp.x * pp.y, gL, jL, kL, lL, oL);

    // Normalize with approximation, and cleanup close to zero. AMD uses
    // APrxLoRsqF1 (bit-hack rsqrt); this port uses the exact inversesqrt.
    vec2 dir2 = dir * dir;
    float dirR = dir2.x + dir2.y;
    bool zro = dirR < (1.0 / 32768.0);
    float dirRf = zro ? 1.0 : inversesqrt(dirR);
    dir.x = zro ? 1.0 : dir.x;
    dir *= dirRf;

    // Transform from {0 to 2} to {0 to 1} range, and shape with square.
    len = len * 0.5;
    len *= len;

    // Stretch kernel {1.0 vert|horz, to sqrt(2.0) on diagonal}.
    float stretch = (dir.x * dir.x + dir.y * dir.y) / max(abs(dir.x), abs(dir.y));

    // Anisotropic length after rotation:
    //   x := 1.0 lerp to 'stretch' on edges
    //   y := 1.0 lerp to 2x on edges
    vec2 len2 = vec2(1.0 + (stretch - 1.0) * len, 1.0 + (-0.5) * len);

    // Based on the amount of 'edge', the window shifts from +/-{sqrt(2.0)
    // to slightly beyond 2.0}.
    float lob = 0.5 + ((1.0 / 4.0 - 0.04) - 0.5) * len;
    // Set distance^2 clipping point to the end of the adjustable window.
    float clp = 1.0 / lob;

    // Accumulation mixed with min/max of the 4 nearest taps (f, g, j, k).
    // AMD computes this on RGB only; alpha is filtered with the same weights
    // and clamped the same way (AMD leaves alpha handling to the caller).
    vec4 min4 = min(min(min(f, g), j), k);
    vec4 max4 = max(max(max(f, g), j), k);

    vec4 aC = vec4(0.0);
    float aW = 0.0;
    easu_accum(aC, aW, vec2( 0.0, -1.0) - pp, dir, len2, lob, clp, b);
    easu_accum(aC, aW, vec2( 1.0, -1.0) - pp, dir, len2, lob, clp, c);
    easu_accum(aC, aW, vec2(-1.0,  1.0) - pp, dir, len2, lob, clp, i);
    easu_accum(aC, aW, vec2( 0.0,  1.0) - pp, dir, len2, lob, clp, j);
    easu_accum(aC, aW, vec2( 0.0,  0.0) - pp, dir, len2, lob, clp, f);
    easu_accum(aC, aW, vec2(-1.0,  0.0) - pp, dir, len2, lob, clp, e);
    easu_accum(aC, aW, vec2( 1.0,  1.0) - pp, dir, len2, lob, clp, k);
    easu_accum(aC, aW, vec2( 2.0,  1.0) - pp, dir, len2, lob, clp, l);
    easu_accum(aC, aW, vec2( 2.0,  0.0) - pp, dir, len2, lob, clp, h);
    easu_accum(aC, aW, vec2( 1.0,  0.0) - pp, dir, len2, lob, clp, g);
    easu_accum(aC, aW, vec2( 1.0,  2.0) - pp, dir, len2, lob, clp, o);
    easu_accum(aC, aW, vec2( 0.0,  2.0) - pp, dir, len2, lob, clp, n);

    // Normalize and dering: clamp to the local min/max of the 4 nearest taps.
    out_color = min(max4, max(min4, aC * (1.0 / aW)));
}
