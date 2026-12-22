//! camfog: a free view fogged as the game's own camera fogs the world.
//!
//! The PICA fogs a fragment by its depth (the window z) through a 128-entry
//! table the game makes each frame from its camera's projection
//! (SceneSystem::Render -> FogContent::CreateZBufLutAndApplyTo). In a
//! battle nearly all of it is in the table's last entry: nothing nearer
//! than 256 units is fogged, then up to a third of the colour by the far
//! plane. With the battle (or My Castle's) free camera the depth is the
//! free camera's, so backing it out a little fogged the field more, and 2
//! start distances out, where cameras.c moves the far plane back with the
//! camera, the table itself changed: the sky and the field washed into the
//! fog's colour at once (dev/reports/camfog.md).
//!
//! Now, while a free view is drawn (cameras.c's `cameras_fog_view`, set by
//! its apply_view):
//!
//! - the table is the game's own (cameras.c puts the game's far back into
//!   the inverse projection the table is made from);
//! - each fogged draw's vertices also give the depth along the **game's**
//!   view axis from the game's eye (`out_fog`, location 6, a linear function
//!   of the clip position: the free view-projection's inverse, then the
//!   game's axis; interpolated with perspective, so exact at every
//!   fragment), and raster.frag looks the fog up with the depth the game's
//!   camera would give that point: A - B / max(z, near), the game's own
//!   z-row. The sky dome, which goes with the eye (cameras3) at the game's
//!   radius, takes its own distance, so it keeps the game's sky.
//!
//! The switch is per draw: shade.vert's Shading `depth_map.z` (0 for every
//! draw the game makes) and the words after its `defaults`; raster.frag's
//! Draw `fog.y` (the game's near; 0 otherwise), `fog.z`, `fog.w` (A, B).
//! raster.frag is the prebuilt SPIR-V (no compiler here), so its fog's
//! depth load is patched (`patch_raster_frag`): with `fog.y` 0 it is the
//! very value it was, so every draw of the game's own camera is unchanged.
//! The depth-writing build (a w-buffer, a depth map the viewport can't
//! hold; none in the battles seen) is left as it was, and so are its draws.
//!
//! FATES_CAMFOG=0 turns it off (the fog of the free camera's own depth).

use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::Arc;

use zakuro_core::System;

use crate::prim::{r32, Draw};

/// cameras.c's `cameras_fog_view`
#[repr(C)]
pub struct FogView {
    pub active: u32,
    pub camera: u32,
    pub axis: [f32; 3],
    pub eye: [f32; 3],
    pub near: f32,
    pub far: f32,
}

static VIEW: AtomicPtr<FogView> = AtomicPtr::new(std::ptr::null_mut());
/// raster.frag was patched (shaded.rs): the draws' switch does something
static PATCHED: AtomicBool = AtomicBool::new(false);
/// the skybg cube build of raster.frag was patched too
static CUBE_PATCHED: AtomicBool = AtomicBool::new(false);

/// the program registers cameras.c's view (main.rs)
pub fn set_view(view: *mut FogView) {
    VIEW.store(view, Ordering::Relaxed);
}

/// dev: FATES_CAMFOG_SELF=1 takes the drawn view for the game's (a check:
/// the fog must then be the plain one)
fn self_test() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::perf::var("FATES_CAMFOG_SELF").is_ok_and(|v| v == "1"))
}

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !crate::perf::var("FATES_CAMFOG").is_ok_and(|v| v == "0"))
}

/// FieldWorld (its camera at +0x34, its sky at +0x10)
const FIELD_WORLD_PTR: u32 = 0x006B_E404;
/// shade.vert's Shading: depth_map.z (the switch), the four words after
/// `defaults` (the game's depth as a function of the clip position)
const SHADING_SWITCH: usize = 430;
const SHADING_CAMFOG: usize = 564;
/// raster.frag's Draw: misc (the fog's mode), fog (colour, near, A, B)
const DRAW_MISC: usize = 48;
const DRAW_FOG: usize = 404;

/// what one frame's free view gives every fogged draw
#[derive(Clone, Copy, Debug, Default)]
pub struct Frame {
    pub frame: u64,
    pub camera: u32,
    /// the game's distance along its axis from the clip position (field
    /// meshes), and the sky's (its own distance scaled to the game's far)
    pub world: Option<[f32; 4]>,
    pub sky: [f32; 4],
    /// the game's near, and its projection's z row: depth = a - b / z
    pub near: f32,
    pub a: f32,
    pub b: f32,
}

#[derive(Default)]
pub struct CamFog {
    frame: Option<Frame>,
    /// draws given the game's fog depth (perf/trace)
    pub draws: u64,
}

fn f(system: &mut System, a: u32) -> f32 {
    f32::from_bits(r32(system, a))
}

/// 4x4 inverse (Gauss-Jordan, f64)
fn invert(m: [[f64; 4]; 4]) -> Option<[[f64; 4]; 4]> {
    let mut a = m;
    let mut inv = [[0f64; 4]; 4];
    for (i, row) in inv.iter_mut().enumerate() {
        row[i] = 1.0;
    }
    for c in 0..4 {
        let p = (c..4).max_by(|&x, &y| a[x][c].abs().total_cmp(&a[y][c].abs()))?;
        if a[p][c].abs() < 1e-12 {
            return None;
        }
        a.swap(c, p);
        inv.swap(c, p);
        let d = a[c][c];
        for k in 0..4 {
            a[c][k] /= d;
            inv[c][k] /= d;
        }
        for r in 0..4 {
            if r != c {
                let x = a[r][c];
                if x != 0.0 {
                    for k in 0..4 {
                        a[r][k] -= x * a[c][k];
                        inv[r][k] -= x * inv[c][k];
                    }
                }
            }
        }
    }
    Some(inv)
}

/// the frame's numbers, from the camera the meshes are drawn with (its view
/// at +0x98, 3x4, and projection at +0x1A8, 4x4, rows, as the vertex
/// programs take them) and cameras.c's game view.
fn frame_for(system: &mut System, camera: u32, view: &FogView) -> Option<Frame> {
    let v: [f32; 12] = std::array::from_fn(|i| f(system, camera + 0x98 + 4 * i as u32));
    let p: [f32; 16] = std::array::from_fn(|i| f(system, camera + 0x1A8 + 4 * i as u32));
    if !v.iter().chain(p.iter()).all(|x| x.is_finite()) {
        return None;
    }
    let mut m = [[0f64; 4]; 4];
    for (r, row) in m.iter_mut().enumerate() {
        for (c, out) in row.iter_mut().enumerate() {
            let mut s = 0f64;
            for k in 0..4 {
                let vk = if k < 3 { v[k * 4 + c] as f64 } else if c == 3 { 1.0 } else { 0.0 };
                s += p[r * 4 + k] as f64 * vk;
            }
            *out = s;
        }
    }
    let inv = invert(m)?;
    let (mut a, mut e) = (view.axis.map(|x| x as f64), view.eye.map(|x| x as f64));
    let (mut n, mut far) = (view.near as f64, view.far as f64);
    if self_test() {
        // dev: the drawn view as the "game's": the depth worked out must be
        // the GPU's own, so the picture the plain one (FATES_CAMFOG_SELF=1)
        let t = [v[3] as f64, v[7] as f64, v[11] as f64];
        a = [-v[8] as f64, -v[9] as f64, -v[10] as f64];
        e = std::array::from_fn(|i| -(v[i] as f64 * t[0] + v[4 + i] as f64 * t[1] + v[8 + i] as f64 * t[2]));
        let (pa, pb) = (p[10] as f64, p[11] as f64);
        n = pb / pa;
        far = pa * n / (pa - 1.0);
    }
    // the game's distance along its axis of a world point P: a.P - a.eye
    let row = [a[0], a[1], a[2], -(a[0] * e[0] + a[1] * e[1] + a[2] * e[2])];
    let world: [f32; 4] = std::array::from_fn(|c| (0..4).map(|k| row[k] * inv[k][c]).sum::<f64>() as f32);
    if !(n > 0.0 && far > n && world.iter().all(|x| x.is_finite())) {
        return None;
    }
    Some(Frame {
        frame: 0,
        camera,
        world: Some(world),
        // the clip w is the free view's own distance along its axis: the
        // dome is round the drawn eye at the game's radius (0.9 of its far
        // plane, FieldSky::OnUpdate reads it after cameras.c put it back)
        sky: [0.0, 0.0, 0.0, 1.0],
        near: n as f32,
        a: (far / (far - n)) as f32,
        b: (n * far / (far - n)) as f32,
    })
}

impl crate::Gfx {
    /// camfog: one DrawMesh call's fogged draws given the game's fog depth
    /// while a free view is drawn (see the module).
    pub(crate) fn camfog_apply(&mut self, system: &mut System, model: u32, state: u32, made: &mut [(Draw, [Option<u64>; 3])]) {
        let p = VIEW.load(Ordering::Relaxed);
        if p.is_null() || made.is_empty() || !PATCHED.load(Ordering::Relaxed) || !on() {
            return;
        }
        // SAFETY: cameras.c's static, written by the game's thread (this one)
        // in the camera's Update, before the frame's draws
        let view = unsafe { &*p };
        let camera = r32(system, state + 8);
        if view.active == 0 || camera == 0 || camera != view.camera {
            return;
        }
        let frame = self.stats.frames;
        let fresh = self.camfog.frame.is_some_and(|f| f.frame == frame && f.camera == camera);
        if !fresh {
            self.camfog.frame = frame_for(system, camera, view).map(|f| Frame { frame, ..f });
        }
        let Some(fr) = self.camfog.frame else { return };
        let world = r32(system, zakuro_core::region::us(FIELD_WORLD_PTR));
        let sky_actor = if world != 0 { r32(system, world + 0x10) } else { 0 };
        let sky = sky_actor != 0 && sky_actor.wrapping_add(0x80) == model;
        let cube = CUBE_PATCHED.load(Ordering::Relaxed);
        let Some(row) = (if sky { Some(fr.sky) } else { fr.world }) else { return };
        for (d, _) in made.iter_mut() {
            let Some(s) = d.shaded.as_mut() else { continue };
            if s.key.writes_depth || s.draw.len() < DRAW_FOG + 4 || s.shading.len() < SHADING_CAMFOG {
                continue;
            }
            if s.draw[DRAW_MISC] & 7 != 5 {
                continue;
            }
            if !cube && crate::skybg::is_cube(s) {
                continue;
            }
            let s = Arc::make_mut(s);
            s.shading[SHADING_SWITCH] = 1f32.to_bits();
            if s.shading.len() < SHADING_CAMFOG + 4 {
                s.shading.resize(SHADING_CAMFOG + 4, 0);
            }
            for (i, x) in row.iter().enumerate() {
                s.shading[SHADING_CAMFOG + i] = x.to_bits();
            }
            s.draw[DRAW_FOG + 1] = fr.near.to_bits();
            s.draw[DRAW_FOG + 2] = fr.a.to_bits();
            s.draw[DRAW_FOG + 3] = fr.b.to_bits();
            self.camfog.draws += 1;
        }
    }
}

/// shade.vert's edits (render/shaded.rs, every build of it): the Shading
/// block's words after `defaults`, the output, and its value.
pub const SHADE_VERT_BLOCK: (&str, &str) = ("    vec4 defaults[16];\n};", "    vec4 defaults[16];\n    // camfog: the game's fog depth from the clip position (camfog.rs)\n    vec4 camfog;\n};");
pub const SHADE_VERT_OUT: (&str, &str) = (
    "layout(location = 5) out vec4 out_view;",
    "layout(location = 5) out vec4 out_view;\n// camfog: the game camera's distance along its axis (camfog.rs)\nlayout(location = 6) out float out_fog;",
);
pub const SHADE_VERT_MAIN: (&str, &str) = (
    "    out_view = vec4(semantic(18u, 0.0), semantic(19u, 0.0), semantic(20u, 0.0), semantic(21u, 1.0));",
    "    out_view = vec4(semantic(18u, 0.0), semantic(19u, 0.0), semantic(20u, 0.0), semantic(21u, 1.0));
    out_fog = depth_map.z != 0.0 ? dot(camfog, vec4(semantic(0u, 0.0), semantic(1u, 0.0), semantic(2u, 0.0), semantic(3u, 0.0))) : 0.0;",
);

/// the skybg cube build of raster.frag (made from its source, skybg.rs):
/// the same switch in its fog's depth, as the patched SPIR-V has it
pub fn cube_source(src: &str) -> String {
    const DEPTH: &str = "float fragment_depth() {\n    return gl_FragCoord.z;\n}";
    const INPUT: &str = "layout(location = 5) in vec4 in_view;";
    if !src.contains(DEPTH) || !src.contains(INPUT) {
        eprintln!("camfog: the cube build of raster.frag has no fog depth to patch");
        return src.to_string();
    }
    CUBE_PATCHED.store(true, Ordering::Relaxed);
    source_patch(src)
}

/// the fog-depth switch in raster.frag's source, as the prebuilt module's
/// word patch (raster_frag) has it; the builds compiled from the source
/// (skybg's cube, pvl's per-vertex lighting) apply it to what they compile
pub(crate) fn source_patch(src: &str) -> String {
    const DEPTH: &str = "float fragment_depth() {\n    return gl_FragCoord.z;\n}";
    const INPUT: &str = "layout(location = 5) in vec4 in_view;";
    src.replace(INPUT, "layout(location = 5) in vec4 in_view;\nlayout(location = 6) in float in_fog;").replace(
        DEPTH,
        "float fragment_depth() {\n    if (fog.y != 0u) {\n        return clamp(uintBitsToFloat(fog.z) - uintBitsToFloat(fog.w) / max(in_fog, uintBitsToFloat(fog.y)), 0.0, 1.0);\n    }\n    return gl_FragCoord.z;\n}",
    )
}

// ---- raster.frag's SPIR-V ----

const OP_EXT_INST_IMPORT: u32 = 11;
const OP_EXT_INST: u32 = 12;
const OP_ENTRY_POINT: u32 = 15;
const OP_TYPE_BOOL: u32 = 20;
const OP_TYPE_INT: u32 = 21;
const OP_TYPE_FLOAT: u32 = 22;
const OP_TYPE_VECTOR: u32 = 23;
const OP_TYPE_STRUCT: u32 = 30;
const OP_TYPE_POINTER: u32 = 32;
const OP_CONSTANT: u32 = 43;
const OP_FUNCTION: u32 = 54;
const OP_VARIABLE: u32 = 59;
const OP_LOAD: u32 = 61;
const OP_ACCESS_CHAIN: u32 = 65;
const OP_DECORATE: u32 = 71;
const OP_BITCAST: u32 = 124;
const OP_FSUB: u32 = 131;
const OP_FDIV: u32 = 136;
const OP_SELECT: u32 = 169;
const OP_INOTEQUAL: u32 = 171;
const DEC_BUILTIN: u32 = 11;
const DEC_LOCATION: u32 = 30;
const DEC_BINDING: u32 = 33;
const BUILTIN_FRAG_COORD: u32 = 15;
const SC_INPUT: u32 = 1;
const SC_UNIFORM: u32 = 2;
const GLSL_FMAX: u32 = 40;
const GLSL_FCLAMP: u32 = 43;

fn inst(op: u32, args: &[u32]) -> Vec<u32> {
    let mut v = Vec::with_capacity(args.len() + 1);
    v.push(((args.len() as u32 + 1) << 16) | op);
    v.extend_from_slice(args);
    v
}

/// raster.frag's (the non-depth-writing build's) fog depth, `gl_FragCoord.z`,
/// made `fog.y != 0 ? clamp(fog.z - fog.w / max(in_fog, fog.y), 0, 1) :
/// gl_FragCoord.z` (as floats), with `in_fog` a new input at location 6.
/// None when the module is not shaped as expected (it is then used as it is).
pub fn patch_raster_frag(words: &[u32]) -> Option<Vec<u32>> {
    if words.len() < 5 || words[0] != 0x0723_0203 {
        return None;
    }
    // the instructions: (start, opcode, operands)
    let mut insts: Vec<(usize, u32, &[u32])> = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let count = (words[i] >> 16) as usize;
        if count == 0 || i + count > words.len() {
            return None;
        }
        insts.push((i, words[i] & 0xFFFF, &words[i + 1..i + count]));
        i += count;
    }
    let find = |op: u32, pred: &dyn Fn(&[u32]) -> bool| insts.iter().find(|(_, o, a)| *o == op && pred(a)).map(|(at, _, a)| (*at, *a));
    let mut bound = words[3];
    let mut fresh = || {
        bound += 1;
        bound - 1
    };
    let glsl = find(OP_EXT_INST_IMPORT, &|a| {
        let bytes: Vec<u8> = a[1..].iter().flat_map(|w| w.to_le_bytes()).collect();
        bytes.starts_with(b"GLSL.std.450")
    })?
    .1[0];
    let frag_coord = find(OP_DECORATE, &|a| a.len() >= 3 && a[1] == DEC_BUILTIN && a[2] == BUILTIN_FRAG_COORD)?;
    let frag_coord_var = frag_coord.1[0];
    // the fog's depth: AccessChain(FragCoord, 2) and its Load, the one use
    let uses: Vec<_> = insts.iter().filter(|(_, o, a)| *o == OP_ACCESS_CHAIN && a.len() == 4 && a[2] == frag_coord_var).collect();
    if uses.len() != 1 {
        return None;
    }
    let (chain_at, _, chain) = *uses[0];
    let float_ptr_input = chain[0];
    let chain_id = chain[1];
    let constant = |ty_pred: &dyn Fn(u32) -> bool, value: u32| find(OP_CONSTANT, &|a| a.len() == 3 && ty_pred(a[0]) && a[2] == value).map(|(_, a)| a[1]);
    let int_type = |id: u32| find(OP_TYPE_INT, &|a| a[0] == id && a[1] == 32).is_some();
    if constant(&int_type, 2) != Some(chain[3]) {
        return None;
    }
    let load_index = insts.iter().position(|(at, _, _)| *at == chain_at)? + 1;
    let (load_at, load_op, load) = *insts.get(load_index)?;
    if load_op != OP_LOAD || load.len() < 3 || load[2] != chain_id {
        return None;
    }
    let float_type = load[0];
    let depth_id = load[1];
    // raster.frag's Draw block (binding 3) and its last member, `fog`, a uvec4
    let draw_var = find(OP_DECORATE, &|a| a.len() >= 3 && a[1] == DEC_BINDING && a[2] == 3)?.1[0];
    let draw_ptr = find(OP_VARIABLE, &|a| a.len() >= 3 && a[1] == draw_var && a[2] == SC_UNIFORM)?.1[0];
    let draw_struct = find(OP_TYPE_POINTER, &|a| a[0] == draw_ptr && a[1] == SC_UNIFORM)?.1[2];
    let members = find(OP_TYPE_STRUCT, &|a| a[0] == draw_struct)?.1;
    let fog_member = (members.len() - 2) as u32;
    let fog_vec = *members.last()?;
    let uvec = find(OP_TYPE_VECTOR, &|a| a[0] == fog_vec && a[2] == 4)?.1;
    let uint_type = uvec[1];
    find(OP_TYPE_INT, &|a| a[0] == uint_type && a[1] == 32 && a[2] == 0)?;
    find(OP_TYPE_FLOAT, &|a| a[0] == float_type && a[1] == 32)?;

    // what the new code needs, found or added before the first function
    let mut globals: Vec<u32> = Vec::new();
    let uint_const = |v: u32, globals: &mut Vec<u32>, fresh: &mut dyn FnMut() -> u32| {
        constant(&|t| t == uint_type, v).unwrap_or_else(|| {
            let id = fresh();
            globals.extend(inst(OP_CONSTANT, &[uint_type, id, v]));
            id
        })
    };
    let c_member = uint_const(fog_member, &mut globals, &mut fresh);
    let c1 = uint_const(1, &mut globals, &mut fresh);
    let c2 = uint_const(2, &mut globals, &mut fresh);
    let c3 = uint_const(3, &mut globals, &mut fresh);
    let c0 = uint_const(0, &mut globals, &mut fresh);
    let float_const = |v: f32, globals: &mut Vec<u32>, fresh: &mut dyn FnMut() -> u32| {
        constant(&|t| t == float_type, v.to_bits()).unwrap_or_else(|| {
            let id = fresh();
            globals.extend(inst(OP_CONSTANT, &[float_type, id, v.to_bits()]));
            id
        })
    };
    let f0 = float_const(0.0, &mut globals, &mut fresh);
    let f1 = float_const(1.0, &mut globals, &mut fresh);
    let bool_type = match find(OP_TYPE_BOOL, &|_| true) {
        Some((_, a)) => a[0],
        None => {
            let id = fresh();
            globals.extend(inst(OP_TYPE_BOOL, &[id]));
            id
        }
    };
    let uint_ptr = match find(OP_TYPE_POINTER, &|a| a[1] == SC_UNIFORM && a[2] == uint_type) {
        Some((_, a)) => a[0],
        None => {
            let id = fresh();
            globals.extend(inst(OP_TYPE_POINTER, &[id, SC_UNIFORM, uint_type]));
            id
        }
    };
    let in_fog = fresh();
    globals.extend(inst(OP_VARIABLE, &[float_ptr_input, in_fog, SC_INPUT]));

    // the code, in the Load's place; the Select takes the Load's id
    let orig = fresh();
    let (py, ny, on, pz, az, a, pw, bw, b, n, zg, zc, q, d, dc) = (fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh(), fresh());
    let mut code: Vec<u32> = Vec::new();
    let mut extra = load[3..].to_vec(); // memory operands, if any
    let mut orig_load = vec![float_type, orig, chain_id];
    orig_load.append(&mut extra);
    code.extend(inst(OP_LOAD, &orig_load));
    code.extend(inst(OP_ACCESS_CHAIN, &[uint_ptr, py, draw_var, c_member, c1]));
    code.extend(inst(OP_LOAD, &[uint_type, ny, py]));
    code.extend(inst(OP_INOTEQUAL, &[bool_type, on, ny, c0]));
    code.extend(inst(OP_ACCESS_CHAIN, &[uint_ptr, pz, draw_var, c_member, c2]));
    code.extend(inst(OP_LOAD, &[uint_type, az, pz]));
    code.extend(inst(OP_BITCAST, &[float_type, a, az]));
    code.extend(inst(OP_ACCESS_CHAIN, &[uint_ptr, pw, draw_var, c_member, c3]));
    code.extend(inst(OP_LOAD, &[uint_type, bw, pw]));
    code.extend(inst(OP_BITCAST, &[float_type, b, bw]));
    code.extend(inst(OP_BITCAST, &[float_type, n, ny]));
    code.extend(inst(OP_LOAD, &[float_type, zg, in_fog]));
    code.extend(inst(OP_EXT_INST, &[float_type, zc, glsl, GLSL_FMAX, zg, n]));
    code.extend(inst(OP_FDIV, &[float_type, q, b, zc]));
    code.extend(inst(OP_FSUB, &[float_type, d, a, q]));
    code.extend(inst(OP_EXT_INST, &[float_type, dc, glsl, GLSL_FCLAMP, d, f0, f1]));
    code.extend(inst(OP_SELECT, &[float_type, depth_id, on, dc, orig]));

    let first_function = insts.iter().find(|(_, o, _)| *o == OP_FUNCTION)?.0;
    let entry_at = find(OP_ENTRY_POINT, &|_| true)?.0;
    let decorate_at = frag_coord.0;
    let mut out = Vec::with_capacity(words.len() + globals.len() + code.len() + 8);
    out.extend_from_slice(&words[..5]);
    for &(at, op, args) in &insts {
        let whole = &words[at..at + 1 + args.len()];
        if at == entry_at {
            out.push(((whole.len() as u32 + 1) << 16) | op);
            out.extend_from_slice(&whole[1..]);
            out.push(in_fog);
        } else if at == load_at {
            out.extend_from_slice(&code);
        } else {
            if at == first_function {
                out.extend_from_slice(&globals);
            }
            out.extend_from_slice(whole);
            if at == decorate_at {
                out.extend(inst(OP_DECORATE, &[in_fog, DEC_LOCATION, 6]));
            }
        }
    }
    out[3] = bound;
    Some(out)
}

/// shaded.rs: raster.frag's words for the renderer's pipelines
pub fn raster_frag(words: Vec<u32>) -> Vec<u32> {
    if !on() {
        return words;
    }
    match patch_raster_frag(&words) {
        Some(p) => {
            PATCHED.store(true, Ordering::Relaxed);
            p
        }
        None => {
            eprintln!("camfog: raster.frag is not shaped as expected; the free camera's fog stays its own");
            words
        }
    }
}

#[cfg(test)]
mod tests {
    fn words() -> Vec<u32> {
        zakuro_gpu::native3d::RASTER_FRAG.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect()
    }

    #[test]
    fn raster_frag_patches() {
        let w = words();
        let p = super::patch_raster_frag(&w).expect("patch");
        assert!(p.len() > w.len());
        assert_eq!(p[0], 0x0723_0203);
        assert!(p[3] > w[3]);
        // every instruction's length adds up to the module
        let mut i = 5;
        while i < p.len() {
            let n = (p[i] >> 16) as usize;
            assert!(n > 0);
            i += n;
        }
        assert_eq!(i, p.len());
    }

    #[test]
    fn inverse() {
        let m = [[2.0, 0.0, 0.0, 1.0], [0.0, 3.0, 0.0, 0.0], [0.0, 0.0, 1.0005, 2.001], [0.0, 0.0, -1.0, 0.0]];
        let inv = super::invert(m).unwrap();
        for r in 0..4 {
            for c in 0..4 {
                let s: f64 = (0..4).map(|k| m[r][k] * inv[k][c]).sum();
                assert!((s - if r == c { 1.0 } else { 0.0 }).abs() < 1e-9);
            }
        }
    }
}
