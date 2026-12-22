//! gfx-perf: per-vertex lighting (option A in docs/deck-performance.md).
//!
//! raster.frag computes the PICA's fragment lighting per pixel — up to eight
//! lights with their lookup tables — for the 70-80% of combat draws that
//! light, and the vertex stage is idle. The 3DS did this lighting per vertex,
//! so this moves it there for the draws that can take it: a lit build of
//! shade.vert computes the lit colors per vertex (raw, unquantized) into two
//! new varyings (locations 7 and 8; 6 is camfog's), and a build of raster.frag
//! compiled from its source reads them, quantizes once after the
//! interpolation and runs the combiners exactly as before.
//!
//! Draws that read a texture inside the lighting — the shadow lookup and bump
//! mapping — stay per-pixel, as do writes_depth draws (their fragment writes
//! gl_FragDepth) and everything when FATES_GFX_PVL is unset. The mode rides
//! the fragment's LIGHTING specialization constant (constant_id 26) in
//! frag_constants: 0 unlit, 1 per-pixel, 3 per-vertex. Naga cannot emit
//! specialization constants, so a mode-3 pipeline's fragment module is
//! compiled per config on the pipeline worker with the constants baked into
//! the source (the same pattern as skybg's cube build and the 2D variants),
//! and its vertex module is the lit build; the pipeline carries no
//! specialization info at all. Generic pipelines never select mode 3, so the
//! fallback while a specialized pipeline compiles is always the per-pixel
//! build, and mode-3 pipelines are never noted to vsprog (their translated
//! twins would use the unlit vertex build), so those draws keep the
//! interpreter vertex program.
//!
//! FATES_GFX_PVL=1 is strict (directional lights only, no view-dependent
//! terms), =2 relaxed (everything but the shadow and bump texture reads:
//! positional lights, attenuation, spotlights and specular become Gouraud
//! approximations — how the 3DS itself looked).

use std::sync::OnceLock;

/// FATES_GFX_PVL: unset/0 off, 1 strict, 2 relaxed.
pub(super) fn mode() -> u32 {
    static MODE: OnceLock<u32> = OnceLock::new();
    *MODE.get_or_init(|| match crate::perf::var("FATES_GFX_PVL").as_deref() {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    })
}

/// the lighting mode for a draw's packed Draw block: 0 unlit, 1 per-pixel,
/// 3 per-vertex. Pure; the caller counts what it uses.
pub(super) fn mode_for(d: &[u32], lighting: bool, writes_depth: bool, pvl: u32) -> u32 {
    if !lighting {
        return 0;
    }
    if pvl == 0 || writes_depth || !eligible(d, pvl) || !reads_lighting(d) {
        return 1;
    }
    3
}

/// whether the draw's lighting can move to the vertex stage. The packed
/// words follow native3d::draw_block and lighting.rs's pack: light_config at
/// 68..72 (x config, y count, z bump, w shadow), light_flags at 72..76, the
/// lights from 108, 36 words each with flags.x at +32.
fn eligible(d: &[u32], pvl: u32) -> bool {
    if d.len() < 108 {
        return false;
    }
    let count = d[69] as usize;
    if count == 0 || count > 8 || d.len() < 108 + count * 36 {
        return false;
    }
    // bump mapping and the shadow lookup read a texture per pixel; a vertex
    // texture read would not sample the same way
    if d[70] & 0x3 != 0 || d[71] & 0x1 != 0 {
        return false;
    }
    if pvl == 1 {
        // strict: no view-dependent terms (half/view vectors, fresnel) and
        // directional lights only — no positional falloff or spot cones
        if d[75] & 0x3 != 0 || d[72] != 0 || d[73] != 0 {
            return false;
        }
        for slot in 0..count {
            let flags = d[108 + slot * 36 + 32];
            if flags & 0x1 == 0 || flags & 0x10 != 0 || flags & 0x20 != 0 {
                return false;
            }
        }
    }
    true
}

/// whether any combiner stage reads the colors lighting produces (sources 1
/// and 2), skipping the stages that pass the previous color on. When no
/// stage reads them the lit colors are dead work wherever they are computed.
/// Conservative: a stage that does anything is assumed to read them.
fn reads_lighting(d: &[u32]) -> bool {
    for stage in 0..6usize {
        let at = 8 * stage;
        if d.len() < at + 5 {
            return true;
        }
        let sources = d[at] & 0x0FFF_0FFF;
        let operands = d[at + 1] & 0x0077_7FFF;
        let combiner = d[at + 2] & 0x000F_000F;
        let scale = d[at + 4] & 0x0003_0003;
        let passthrough = sources & 0x000F_000F == 0x000F_000F && operands & 0x700F == 0 && combiner == 0 && scale == 0;
        if passthrough {
            continue;
        }
        for shift in [0u32, 4, 8, 16, 20, 24] {
            if matches!((sources >> shift) & 0xF, 1 | 2) {
                return true;
            }
        }
    }
    false
}

/// one edit of a shader's source, said once when the text isn't there (the
/// same rule as shaded.rs's patch: an edit that matches nothing must not
/// drop its feature silently)
fn patch(src: &str, what: &str, from: &str, to: &str) -> String {
    if !src.contains(from) {
        crate::perf::warn_once(format!("gfx-perf: pvl's {what} edit found nothing to change; per-vertex lighting is off"));
    }
    src.replace(from, to)
}

/// shade.vert with the per-vertex lighting added: the declarations before
/// the vertex buffers, the lit outputs written at the end of main(). This
/// build always computes the lighting — it is only used for mode-3
/// pipelines, which the worker makes with it.
pub(super) fn vertex_source(base: &str) -> String {
    let src = base.replace('\r', "");
    let src = patch(&src, "declarations", DECL_ANCHOR, &format!("{DECLARATIONS}\n{DECL_ANCHOR}"));
    patch(&src, "epilogue", EPILOGUE_ANCHOR, &format!("{EPILOGUE_ANCHOR}\n{EPILOGUE}"))
}

const DECL_ANCHOR: &str = "layout(std430, set = 0, binding = 5) readonly buffer Program {";
const EPILOGUE_ANCHOR: &str = "    out_view = vec4(semantic(18u, 0.0), semantic(19u, 0.0), semantic(20u, 0.0), semantic(21u, 1.0));";

/// the vertex stage's lighting: raster.frag's Draw block and Tables (the
/// same declarations, so the packed words mean the same thing in both
/// stages), the lookup tables' indices, and shade_raw — raster.frag's
/// shade() without the shadow and bump texture reads (draws using them never
/// come here) and without the final quantize: the colors are interpolated
/// raw and quantized once in the fragment stage.
const DECLARATIONS: &str = r#"// gfx-perf: per-vertex lighting (pvl.rs)
struct Light {
    vec4 specular0;
    vec4 specular1;
    vec4 diffuse;
    vec4 ambient;
    vec4 position;
    vec4 direction;
    vec4 spot;
    vec4 distance;
    uvec4 flags;
};

layout(std140, set = 0, binding = 3) uniform Draw {
    uvec4 tev[12];
    uvec4 misc;
    uvec4 units[3];
    uvec4 flags;
    uvec4 light_config;
    uvec4 light_flags;
    uvec4 lookups[7];
    vec4 global_ambient;
    Light lights[8];
    uvec4 proctex[2];
    uvec4 fog;
};

layout(std430, set = 0, binding = 4) readonly buffer Tables {
    vec2 tables[];
};

const uint DISTRIBUTION0 = 0u;
const uint DISTRIBUTION1 = 1u;
const uint FRESNEL = 3u;
const uint REFLECT_BLUE = 4u;
const uint REFLECT_GREEN = 5u;
const uint REFLECT_RED = 6u;
const uint SPOTLIGHT = 8u;
const uint DISTANCE = 16u;

float lookup(uint table, uint entry, float delta) {
    vec2 value = tables[table * 256u + entry];
    return value.x + value.y * delta;
}

vec3 rotate(vec4 q, vec3 v) {
    vec3 inner = cross(q.xyz, v);
    return v + 2.0 * cross(q.xyz, inner + v * q.w);
}

void shade_raw(vec4 quaternion, vec3 view, out vec4 diffuse_out, out vec4 specular_out) {
    float length_q = length(quaternion);
    vec4 q = length_q > 0.0 ? quaternion / length_q : vec4(0.0, 0.0, 0.0, 1.0);

    uint config = light_config.x;
    vec3 normal = rotate(q, vec3(0.0, 0.0, 1.0));
    vec3 tangent = config == 8u ? rotate(q, vec3(1.0, 0.0, 0.0)) : vec3(1.0, 0.0, 0.0);
    bool needs_half = (light_flags.w & 1u) != 0u;
    bool needs_view = (light_flags.w & 2u) != 0u;
    vec3 norm_view = needs_view ? normalize(view) : vec3(0.0);

    vec4 diffuse_sum = vec4(0.0, 0.0, 0.0, 1.0);
    vec4 specular_sum = vec4(0.0, 0.0, 0.0, 1.0);
    uint count = light_config.y;
    for (uint slot = 0u; slot < count; slot++) {
        Light light = lights[slot];
        uint flags = light.flags.x;
        uint number = light.flags.y;
        bool two_sided = (flags & 2u) != 0u;
        vec3 light_vector = (flags & 1u) != 0u ? light.direction.xyz : normalize(light.position.xyz + view);
        vec3 half_vector = vec3(0.0);
        vec3 half_unit = vec3(0.0);
        if (needs_half) {
            half_vector = norm_view + light_vector;
            half_unit = normalize(half_vector);
        }

        float distance = 1.0;
        if ((flags & 16u) != 0u) {
            vec3 offset = -view - light.position.xyz;
            float place = clamp(light.distance.y * length(offset) + light.distance.x, 0.0, 1.0);
            float entry = clamp(floor(place * 256.0), 0.0, 255.0);
            distance = lookup(DISTANCE + number, uint(entry), place * 256.0 - entry);
        }

        float values[7];
        for (uint i = 0u; i < 7u; i++) {
            values[i] = 1.0;
            uvec4 l = lookups[i];
            if (l.x == 0u || (i == 6u && (flags & 32u) == 0u)) {
                continue;
            }
            float result = 0.0;
            switch (l.y) {
                case 0u: result = dot(normal, half_unit); break;
                case 1u: result = dot(norm_view, half_unit); break;
                case 2u: result = dot(normal, norm_view); break;
                case 3u: result = dot(light_vector, normal); break;
                case 4u: result = dot(light_vector, light.spot.xyz); break;
                case 5u:
                    if (config == 8u) {
                        float along = dot(normal, half_unit);
                        result = dot(half_unit - normal * along, tangent);
                    }
                    break;
                default: break;
            }
            uint entry;
            float delta;
            if (l.z != 0u) {
                result = two_sided ? abs(result) : max(result, 0.0);
                float e = clamp(floor(result * 256.0), 0.0, 255.0);
                entry = uint(e);
                delta = result * 256.0 - e;
            } else {
                float e = clamp(floor(result * 128.0), -128.0, 127.0);
                entry = uint(int(e)) & 0xFFu;
                delta = result * 128.0 - e;
            }
            uint table = i == 0u ? DISTRIBUTION0
                : i == 1u ? DISTRIBUTION1
                : i == 2u ? FRESNEL
                : i == 3u ? REFLECT_RED
                : i == 4u ? REFLECT_GREEN
                : i == 5u ? REFLECT_BLUE
                : SPOTLIGHT + number;
            values[i] = uintBitsToFloat(l.w) * lookup(table, entry, delta);
        }

        float spot = values[6];
        float red = values[3];
        vec3 reflect_color = vec3(red, lookups[4].x != 0u ? values[4] : red, lookups[5].x != 0u ? values[5] : red);
        vec3 specular0 = light.specular0.rgb * values[0];
        vec3 specular1 = values[1] * reflect_color * light.specular1.rgb;

        // only the last light applies fresnel
        if (slot == count - 1u && lookups[2].x != 0u) {
            if (light_flags.x != 0u) {
                diffuse_sum.a = values[2];
            }
            if (light_flags.y != 0u) {
                specular_sum.a = values[2];
            }
        }

        float facing = dot(light_vector, normal);
        facing = two_sided ? abs(facing) : max(facing, 0.0);
        float highlights = light_flags.z != 0u && facing == 0.0 ? 0.0 : 1.0;
        if ((flags & 12u) != 0u) {
            float length2 = dot(half_vector, half_vector);
            float factor = length2 == 0.0 ? 0.0 : min(facing / length2, 1.0);
            if ((flags & 4u) != 0u) {
                specular0 *= factor;
            }
            if ((flags & 8u) != 0u) {
                specular1 *= factor;
            }
        }

        vec3 diffuse = (light.diffuse.rgb * facing + light.ambient.rgb) * distance * spot;
        vec3 specular = (specular0 + specular1) * highlights * distance * spot;
        diffuse_sum.rgb += diffuse;
        specular_sum.rgb += specular;
    }

    diffuse_sum.rgb += global_ambient.rgb;
    diffuse_out = diffuse_sum;
    specular_out = specular_sum;
}

layout(location = 7) out vec4 out_lit_primary;
layout(location = 8) out vec4 out_lit_secondary;"#;

/// written at the end of main(), after the plain outputs: the lit colors, raw
const EPILOGUE: &str = r#"    out_lit_primary = clamp(out_color, 0.0, 1.0);
    out_lit_secondary = vec4(0.0, 0.0, 0.0, 1.0);
    shade_raw(out_quaternion, out_view.xyz, out_lit_primary, out_lit_secondary);"#;

/// raster.frag's source with the per-vertex build's edits: the two lit
/// varyings, the quantize helper, and the mode-3 branch that reads them
/// instead of shading per pixel. The specialization constants stay as
/// declarations here; bake_constants turns them into plain constants for the
/// per-config builds (naga cannot emit specialization constants). Naga also
/// wants the samplers split (compile_baked remaps the words back to the
/// combined bindings) and does not know `precise`.
pub(super) fn fragment_source() -> Result<String, String> {
    let mut s = zakuro_gpu::native3d::RASTER_FRAG_SOURCE.replace('\r', "").replace("precise ", "");
    s = patch(
        &s,
        "varyings",
        "layout(location = 5) in vec4 in_view;",
        "layout(location = 5) in vec4 in_view;\nlayout(location = 7) in vec4 in_lit_primary;\nlayout(location = 8) in vec4 in_lit_secondary;",
    );
    s = patch(
        &s,
        "quantize",
        "float quantize(float c) {\n    return floor(clamp(c, 0.0, 1.0) * 255.0) / 255.0;\n}",
        "float quantize(float c) {\n    return floor(clamp(c, 0.0, 1.0) * 255.0) / 255.0;\n}\n\nvec4 quantize_color(vec4 c) {\n    return vec4(quantize(c.r), quantize(c.g), quantize(c.b), quantize(c.a));\n}",
    );
    s = patch(
        &s,
        "branch",
        "    if (LIGHTING != 0u) {\n        shade(textures, fragment_primary, fragment_secondary);\n    }",
        "    if (LIGHTING == 3u) {\n        fragment_primary = quantize_color(in_lit_primary);\n        fragment_secondary = quantize_color(in_lit_secondary);\n    } else if (LIGHTING != 0u) {\n        shade(textures, fragment_primary, fragment_secondary);\n    }",
    );
    // camfog's fog depth, as the prebuilt module's word patch has it
    if crate::camfog::on() {
        s = crate::camfog::source_patch(&s);
    }
    // naga wants separate images and samplers; compile_baked remaps the
    // sampler bindings back onto the combined descriptors at 0..3
    for i in 0..3 {
        let old = format!("layout(set = 0, binding = {i}) uniform sampler2D texture{i};");
        let new = format!(
            "layout(set = 0, binding = {i}) uniform texture2D texture{i}_image;\nlayout(set = 0, binding = {}) uniform sampler texture{i}_sampler;",
            16 + i
        );
        if !s.contains(&old) {
            return Err(format!("pvl fragment: no texture{i}"));
        }
        s = s.replace(&old, &new).replace(&format!("texture(texture{i}, "), &format!("texture(sampler2D(texture{i}_image, texture{i}_sampler), "));
    }
    Ok(s)
}

/// the specialization constants baked into the source as plain constants:
/// every `layout(constant_id = N) const uint NAME = 0u;` line becomes
/// `const uint NAME = <value>u;` (all the declarations default to 0u)
pub(super) fn bake_constants(src: &str, constants: &[u32; 30]) -> String {
    src.lines()
        .map(|l| {
            if let Some(rest) = l.strip_prefix("layout(constant_id = ") {
                if let Some((id, decl)) = rest.split_once(") ") {
                    if let Ok(id) = id.parse::<usize>() {
                        if id < 30 {
                            if let Some((head, _)) = decl.rsplit_once("= ") {
                                return format!("{head}= {}u;", constants[id]);
                            }
                        }
                    }
                }
            }
            l.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// one config's fragment module: the source with the constants baked, through
/// naga, then the sampler bindings moved from 16..19 back onto the combined
/// descriptors at 0..3 (both the image and the sampler of a unit read the one
/// combined descriptor, as skybg's cube build does)
pub(super) fn compile_baked(src: &str, constants: &[u32; 30]) -> Result<Vec<u32>, String> {
    let src = bake_constants(src, constants);
    let mut words = super::glsl_to_spirv(&src, naga::ShaderStage::Fragment)?;
    // OpDecorate <var> Binding 16+i -> i
    let (mut at, mut moved) = (5usize, 0);
    while at < words.len() {
        let (count, op) = ((words[at] >> 16) as usize, words[at] & 0xFFFF);
        if count == 0 {
            break;
        }
        if op == 71 && count == 4 && words[at + 2] == 33 && (16..19).contains(&words[at + 3]) {
            words[at + 3] -= 16;
            moved += 1;
        }
        at += count;
    }
    if moved != 3 {
        return Err(format!("pvl fragment: {moved} sampler bindings remapped"));
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    #[test]
    fn bake_timing() {
        // gfx-perf: what one config's naga bake costs — the storm's unit price
        let src = super::fragment_source().expect("fragment source");
        let mut c = [0u32; 30];
        c[26] = 3;
        let started = std::time::Instant::now();
        let words = super::compile_baked(&src, &c).expect("bake");
        eprintln!("pvl bake: {:.0} ms for {} words", started.elapsed().as_secs_f64() * 1e3, words.len());
        assert!(!words.is_empty());
    }

    fn lit_block() -> Vec<u32> {
        let mut d = vec![0u32; 400];
        d[69] = 1; // one light
        d[108 + 32] = 0x1; // directional
        d[0] = 0x1; // stage 0 reads the fragment's primary color
        d
    }

    #[test]
    fn mode_selection() {
        let lit = lit_block();
        assert_eq!(super::mode_for(&lit, false, false, 1), 0, "unlit");
        assert_eq!(super::mode_for(&lit, true, false, 0), 1, "pvl off");
        assert_eq!(super::mode_for(&lit, true, false, 1), 3, "strict eligible");
        assert_eq!(super::mode_for(&lit, true, false, 2), 3, "relaxed eligible");
        assert_eq!(super::mode_for(&lit, true, true, 1), 1, "writes_depth stays per-pixel");

        let mut d = lit.clone();
        d[70] = 1; // bump mode
        assert_eq!(super::mode_for(&d, true, false, 2), 1, "bump stays per-pixel");
        let mut d = lit.clone();
        d[71] = 1; // global shadow
        assert_eq!(super::mode_for(&d, true, false, 2), 1, "shadow stays per-pixel");

        let mut d = lit.clone();
        d[108 + 32] = 0x0; // positional light
        assert_eq!(super::mode_for(&d, true, false, 1), 1, "positional: strict stays per-pixel");
        assert_eq!(super::mode_for(&d, true, false, 2), 3, "positional: relaxed goes per-vertex");
        let mut d = lit.clone();
        d[108 + 32] = 0x1 | 0x20; // spotlight
        assert_eq!(super::mode_for(&d, true, false, 1), 1, "spotlight: strict stays per-pixel");
        assert_eq!(super::mode_for(&d, true, false, 2), 3, "spotlight: relaxed goes per-vertex");
        let mut d = lit.clone();
        d[108 + 32] = 0x1 | 0x10; // distance attenuation
        assert_eq!(super::mode_for(&d, true, false, 1), 1, "attenuation: strict stays per-pixel");

        let mut d = lit.clone();
        d[75] = 1; // half-vector user
        assert_eq!(super::mode_for(&d, true, false, 1), 1, "half vector: strict stays per-pixel");
        assert_eq!(super::mode_for(&d, true, false, 2), 3, "half vector: relaxed goes per-vertex");
        let mut d = lit.clone();
        d[72] = 1; // fresnel into the primary alpha
        assert_eq!(super::mode_for(&d, true, false, 1), 1, "fresnel: strict stays per-pixel");

        let mut d = lit.clone();
        d[0] = 0; // no stage reads the lit colors
        assert_eq!(super::mode_for(&d, true, false, 1), 1, "unused lighting stays per-pixel");

        let mut d = lit.clone();
        d.truncate(60); // a short block
        assert_eq!(super::mode_for(&d, true, false, 1), 1, "short block stays per-pixel");
        let mut d = lit.clone();
        d[69] = 0; // no lights
        assert_eq!(super::mode_for(&d, true, false, 1), 1, "no lights stays per-pixel");
    }

    /// the vertex edits land, from an LF and a CRLF checkout alike
    #[test]
    fn vertex_edits_land() {
        let lf = zakuro_gpu::native3d::SHADE_VERT.replace('\r', "");
        let crlf = lf.replace('\n', "\r\n");
        for source in [&lf, &crlf] {
            let src = super::vertex_source(source);
            assert!(src.contains("void shade_raw("), "shade_raw");
            assert!(src.contains("layout(location = 7) out vec4 out_lit_primary;"), "out 7");
            assert!(src.contains("layout(location = 8) out vec4 out_lit_secondary;"), "out 8");
            assert!(src.contains("shade_raw(out_quaternion, out_view.xyz, out_lit_primary, out_lit_secondary);"), "epilogue");
            assert!(!src.contains("constant_id"), "no specialization constants in the vertex build");
            assert!(!src.contains('\r'));
        }
    }

    /// a config's fragment build compiles with its constants baked and the
    /// samplers remapped onto the combined bindings
    #[test]
    fn fragment_compiles() {
        let src = super::fragment_source().expect("the pvl fragment source");
        let mut constants = [0u32; 30];
        constants[26] = 3; // LIGHTING: per-vertex
        constants[29] = 0; // DYNAMIC off
        let words = super::compile_baked(&src, &constants).expect("the pvl fragment builds");
        // no specialization constants left: everything is baked (walk the
        // instruction stream — operand words can carry any value)
        let (mut at, mut spec) = (5usize, 0);
        while at < words.len() {
            let (count, op) = ((words[at] >> 16) as usize, words[at] & 0xFFFF);
            if count == 0 {
                break;
            }
            if matches!(op, 48 | 49 | 50 | 51) {
                // OpSpecConstantTrue/False/Constant/Composite
                spec += 1;
            }
            at += count;
        }
        assert_eq!(spec, 0, "a specialization constant was left");
        // no sampler binding left at 16..19
        let (mut at, mut left) = (5usize, 0);
        while at < words.len() {
            let (count, op) = ((words[at] >> 16) as usize, words[at] & 0xFFFF);
            if count == 0 {
                break;
            }
            if op == 71 && count == 4 && words[at + 2] == 33 && (16..19).contains(&words[at + 3]) {
                left += 1;
            }
            at += count;
        }
        assert_eq!(left, 0, "sampler bindings left at 16..19");
    }

    /// the vertex build compiles too
    #[test]
    fn vertex_compiles() {
        let src = super::vertex_source(&zakuro_gpu::native3d::SHADE_VERT);
        super::super::glsl_to_spirv(&src, naga::ShaderStage::Vertex).expect("the pvl vertex build compiles");
    }
}
