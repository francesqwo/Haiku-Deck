//! introfps: the game's vertex programs translated to GLSL (issue #29).
//!
//! shade.vert runs a PICA vertex program by interpreting it, an instruction
//! at a time, for every vertex of every 3D draw: a loop, a switch on the
//! opcode, the operands' registers picked from arrays by index. That is
//! much of what a 3D scene costs the GPU, and it costs it per vertex, so it
//! does not shrink with the render scale. Issue #29: in the title's class
//! demo, its grassy battle fields (thousands of tufts) fell from 144 to
//! under 60 pictures a second on a Radeon, at 1x as at 5x, which fits a
//! cost per vertex. Translated, the same pictures take 7-20% less GPU time
//! at 5x and 18-40% less at 1x on an RTX 4090 (dev/reports/introfps.md).
//!
//! The programs are few and fixed (the game's own), so each is translated
//! once, by zakuro-gpu's translator (`shader::translate_native_run`, the
//! one the emulated hardware rasterizer used: operation for operation what
//! the interpreter does), into the `run()` of a copy of the very shade.vert
//! the draw would have used (upright, or drawdist's batch build, every
//! patch in it), so everything else a draw does is unchanged: the same
//! Shading block, the same outputs' places read as it runs, the same
//! wide2/wideart/haze/batch edits.
//!
//! A translated pipeline is made on a thread of its own, below normal
//! priority, through a pipeline cache of its own kept on disk
//! (`fates-gfx-vs.bin` beside fates-gfx.bin): a draw whose translated
//! pipeline is not ready yet draws with the interpreter, as before, so no
//! frame ever waits for a compile. A program the translator declines (or a
//! shader that does not build) stays interpreted.
//!
//! FATES_VSPROG=0 turns it off (every draw interpreted, as before);
//! FATES_VSPROG_WAIT=1 has a draw wait for its translated pipeline (tests,
//! so a headless run draws the same from its first frame).

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::Arc;

use ash::vk;

use crate::scene::{Key, Shaded};

/// what an interpreter pipeline was made from, so its translated twin is
/// made the same way with the translated vertex shader.
#[derive(Clone, Copy)]
pub struct Spec {
    pub key: Key,
    pub layout: vk::PipelineLayout,
    pub fs: vk::ShaderModule,
    pub fs_depth: vk::ShaderModule,
    pub render_pass: vk::RenderPass,
    pub samples: u32,
    pub shading: f32,
    pub batch: bool,
    /// gfx-perf: the fragment specialization constants the pipeline was made
    /// with (shaded.rs's frag_constants); None: the generic DYNAMIC build
    pub frag: Option<[u32; 30]>,
}

/// makes a pipeline from a spec with the vertex shader given (shaded.rs's
/// make_shaded_at)
pub type Make = fn(&ash::Device, vk::PipelineCache, &Spec, vk::ShaderModule) -> Result<vk::Pipeline, vk::Result>;
/// GLSL to SPIR-V as the renderer compiles shade.vert
pub type Compile = fn(&str) -> Result<Vec<u32>, String>;

struct Job {
    program: Arc<Vec<u32>>,
    entry: u32,
    interp: vk::Pipeline,
    spec: Spec,
}

/// (program's Arc address, entry point, interpreter pipeline)
type Slot = (usize, u32, vk::Pipeline);

struct Done {
    slot: Slot,
    pipeline: Option<vk::Pipeline>,
}

/// the shade.vert sources a translated program goes into: the text before
/// the interpreter's run() and from its end on (plain, batch).
pub struct Templates {
    pub plain: String,
    pub batch: String,
}

fn split(source: &str) -> Option<(String, String)> {
    let start = source.find("void run() {")?;
    let end = source.find("// a semantic component's value")?;
    (start < end).then(|| (source[..start].to_owned(), source[end..].to_owned()))
}

/// the uniforms as a translated run reads them; a batch of tufts moves each
/// instance's palette rows and wind (drawdist.rs) as the interpreter's
/// patched source() does
fn uniform_helpers(batch: bool) -> String {
    if batch {
        format!(
            "vec4 dd_uniform(int uniform_index) {{\n    {}\n}}\n\nvec4 uniform_at(int index) {{\n    return dd_uniform(index);\n}}\n\n",
            crate::drawdist::SHADE_VERT_UNIFORM.1
        )
    } else {
        "vec4 uniform_at(int index) {\n    return index >= 0 && index < 96 ? floats[index] : vec4(0.0);\n}\n\n".to_owned()
    }
}

/// `floats[N]` read through dd_uniform(N), for a batch's translated run
fn batch_reads(run: &str) -> String {
    let mut out = String::with_capacity(run.len() + 256);
    let mut rest = run;
    while let Some(at) = rest.find("floats[") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 7..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && after.as_bytes().get(digits) == Some(&b']') {
            out.push_str("dd_uniform(");
            out.push_str(&after[..digits]);
            out.push(')');
            rest = &after[digits + 1..];
        } else {
            out.push_str("floats[");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// gfx-perf: main's input-register loop fetches only the registers the
/// translated program reads (plus register 0, which the haze epilogue reads
/// as the normal), rather than all sixteen from the vertex buffer
fn fetch_inputs(after: &str, read: u16) -> String {
    let all = "    for (uint r = 0u; r < 16u; r++) {\n        inputs[r] = input_register(r);\n    }\n";
    if !after.contains(all) {
        return after.to_owned();
    }
    let mut lines = String::new();
    for r in 0..16u16 {
        if r == 0 || read & (1 << r) != 0 {
            lines.push_str(&format!("    inputs[{r}] = input_register({r}u);\n"));
        }
    }
    after.replacen(all, &lines, 1)
}

/// gfx-perf: rewrite `array[N]` to a scalar variable `prefixN` (N constant).
/// Marks every index used in `used`; returns None if any index is not a
/// small constant (the program then stays on the array path).
fn rename_indexed(src: &str, array: &str, prefix: &str, used: &mut [bool; 16]) -> Option<String> {
    let needle = format!("{array}[");
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(at) = rest.find(&needle) {
        out.push_str(&rest[..at]);
        let after = &rest[at + needle.len()..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || digits > 2 || after.as_bytes().get(digits) != Some(&b']') {
            return None;
        }
        let idx: usize = after[..digits].parse().ok()?;
        out.push_str(prefix);
        out.push_str(&after[..digits]);
        rest = &after[digits + 1..];
        if idx < 16 {
            used[idx] = true;
        } else {
            return None;
        }
    }
    out.push_str(rest);
    Some(out)
}

/// remove one top-level function (by its signature prefix) from a template;
/// a translated shader does not need the interpreter's helpers
fn strip_function(mut src: String, signature: &str) -> String {
    let Some(at) = src.find(signature) else {
        return src;
    };
    let line_start = src[..at].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let Some(open_rel) = src[at..].find('{') else {
        return src;
    };
    let open = at + open_rel;
    let mut depth = 0i32;
    let mut end = None;
    for (i, c) in src[open..].bytes().enumerate() {
        match c {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(open + i + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    if let Some(mut e) = end {
        if src.as_bytes().get(e) == Some(&b'\n') {
            e += 1;
        }
        let mut out = String::with_capacity(src.len());
        out.push_str(&src[..line_start]);
        out.push_str(&src[e..]);
        src = out;
    }
    src
}

/// gfx-perf: translated programs with scalar inputs/temps/outputs instead of
/// the 16-entry vec4 arrays: constant-index registers become ordinary
/// variables so the compiler sees their real liveness (the arrays forced
/// 256 VGPRs, the hardware cap, and spilled SGPRs). The dead interpreter
/// helpers are dropped with them.
fn scalarize(before: &str, run: &str, after: &str, read: u16, uniform: &str) -> Option<String> {
    let mut temps = [false; 16];
    let mut outputs_used = [false; 16];
    let mut inputs_used = [false; 16];
    let run = rename_indexed(run, "temps", "t", &mut temps)?;
    let run = rename_indexed(&run, "outputs", "o", &mut outputs_used)?;
    let run = rename_indexed(&run, "inputs", "i", &mut inputs_used)?;
    if run.contains("temps[") || run.contains("outputs[") || run.contains("inputs[") {
        return None;
    }
    let _ = read;

    let mut after = after.to_owned();
    let loop_all = "    for (uint r = 0u; r < 16u; r++) {\n        inputs[r] = input_register(r);\n    }\n";
    if !after.contains(loop_all) {
        return None;
    }
    let mut fetch = String::new();
    for r in 0..16usize {
        if r == 0 || inputs_used[r] {
            fetch.push_str(&format!("    i{r} = input_register({r}u);\n"));
        }
    }
    after = after.replacen(loop_all, &fetch, 1);
    let loop_init = "    for (int i = 0; i < 16; i++) {\n        temps[i] = vec4(0.0, 0.0, 0.0, 1.0);\n        outputs[i] = vec4(0.0);\n    }\n";
    if !after.contains(loop_init) {
        return None;
    }
    after = after.replacen(loop_init, "", 1);
    after = after.replace("inputs[0]", "i0");
    if after.contains("inputs[") || after.contains("temps[") {
        return None;
    }

    let mut before = before.to_owned();
    for sig in [
        "vec4 source(uint register",
        "vec4 operand(uint descriptor",
        "void write_masked(uint register",
        "bool compare(uint mode",
        "bool flow_condition(uint word",
        "void arithmetic(uint word",
        "void multiply_add(uint word",
    ] {
        before = strip_function(before, sig);
    }
    for r in 0..16usize {
        if r == 0 || inputs_used[r] {
            before.push_str(&format!("vec4 i{r};\n"));
        }
    }

    let mut decl = String::new();
    for (i, used) in temps.iter().enumerate() {
        if *used {
            decl.push_str(&format!("    vec4 t{i} = vec4(0.0, 0.0, 0.0, 1.0);\n"));
        }
    }
    for (i, used) in outputs_used.iter().enumerate() {
        if *used {
            decl.push_str(&format!("    vec4 o{i} = vec4(0.0);\n"));
        }
    }
    let head = "void run() {\n";
    let run = run.strip_prefix(head)?;
    let mut run = format!("{head}{decl}{run}");
    let mut copies = String::new();
    for i in 0..16usize {
        if outputs_used[i] {
            copies.push_str(&format!("    outputs[{i}] = o{i};\n"));
        } else {
            copies.push_str(&format!("    outputs[{i}] = vec4(0.0);\n"));
        }
    }
    let close = run.rfind('}')?;
    run.insert_str(close, &copies);
    Some(format!("{before}{uniform}{run}\n{after}"))
}

/// a program's whole translated shade.vert, or why it stays interpreted
pub fn source(templates: &Templates, program: &[u32], entry: u32, batch: bool) -> Result<String, String> {
    let (run, read) = zakuro_gpu::shader::translate_native_run(program, entry)?;
    let run = if batch { batch_reads(&run) } else { run };
    let (before, after) = split(if batch { &templates.batch } else { &templates.plain }).ok_or("shade.vert has no run() to replace")?;
    let uniform = uniform_helpers(batch);
    if crate::perf::var("FATES_GFX_VSCALAR").ok().as_deref() != Some("0") {
        if let Some(scalar) = scalarize(&before, &run, &after, read, &uniform) {
            return Ok(scalar);
        }
    }
    Ok(format!("{before}{uniform}{run}\n{}", fetch_inputs(&after, read)))
}

/// dev (FATES_VSPROG_ALT=1): every other top-screen render interpreted, the
/// others translated, so a GPU timing log compares the two under the same
/// load (a "vsalt" point before each top render, a = 1 translated)
static ALT_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn alternating() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::perf::var("FATES_VSPROG_ALT").is_ok_and(|v| v == "1"))
}

/// dev: FATES_VSPROG_PROBE=<name> with FATES_VSPROG_ALT=1: what the
/// alternation's "off" renders leave out instead (none given: the
/// translation)
pub fn probe_off(name: &str) -> bool {
    static PROBE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    alternating() && ALT_OFF.load(std::sync::atomic::Ordering::Relaxed) && PROBE.get_or_init(|| crate::perf::var("FATES_VSPROG_PROBE").unwrap_or_default()) == name
}

/// a top-screen render starts (render.rs): the dev alternation's next turn
pub fn top_render() {
    if alternating() {
        let off = !ALT_OFF.load(std::sync::atomic::Ordering::Relaxed);
        ALT_OFF.store(off, std::sync::atomic::Ordering::Relaxed);
        zakuro_gpu::smooth::point("vsalt", std::time::Instant::now(), !off as i64, 0.0);
    }
}

fn enabled() -> bool {
    !crate::perf::var("FATES_VSPROG").is_ok_and(|v| v == "0")
}

fn cache_path() -> Option<std::path::PathBuf> {
    if std::env::var("FATES_GFX_PIPELINE_CACHE").is_ok_and(|v| v == "0") {
        return None;
    }
    let dir = std::env::var_os("LOCALAPPDATA").or_else(|| std::env::var_os("HOME")).filter(|v| !v.is_empty())?;
    Some(std::path::PathBuf::from(dir).join("haiku").join("pipelines").join("fates-gfx-vs.bin"))
}

/// the translated programs of one renderer
pub struct VsProgs {
    on: bool,
    wait: bool,
    /// interpreter pipeline -> what it was made from
    specs: HashMap<vk::Pipeline, Spec>,
    slots: HashMap<Slot, Option<vk::Pipeline>>,
    /// the programs asked about, kept so their addresses stay theirs
    keep: HashMap<usize, Arc<Vec<u32>>>,
    jobs: Option<mpsc::Sender<Job>>,
    done: mpsc::Receiver<Done>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// set when the renderer goes: the worker leaves the jobs still queued
    quit: Arc<std::sync::atomic::AtomicBool>,
    pub translated: u64,
    pub declined: u64,
}

impl VsProgs {
    pub fn new(device: ash::Device, templates: Templates, make: Make, compile: Compile) -> VsProgs {
        let on = enabled() && split(&templates.plain).is_some() && split(&templates.batch).is_some();
        let wait = crate::perf::var("FATES_VSPROG_WAIT").is_ok_and(|v| v == "1");
        let (jobs, inbox) = mpsc::channel::<Job>();
        let (outbox, done) = mpsc::channel::<Done>();
        let quit = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let quitting = quit.clone();
        let worker = on
            .then(|| {
                std::thread::Builder::new()
                    .name("vertex programs".to_owned())
                    .spawn(move || work(device, templates, make, compile, inbox, outbox, quitting))
                    .ok()
            })
            .flatten();
        VsProgs {
            on: on && worker.is_some(),
            wait,
            specs: HashMap::new(),
            slots: HashMap::new(),
            keep: HashMap::new(),
            jobs: Some(jobs),
            done,
            worker,
            quit,
            translated: 0,
            declined: 0,
        }
    }

    /// an interpreter pipeline was made
    pub fn note(&mut self, interp: vk::Pipeline, spec: Spec) {
        if self.on {
            self.specs.insert(interp, spec);
        }
    }

    fn take(&mut self, done: Done) {
        if done.pipeline.is_some() {
            self.translated += 1;
        } else {
            self.declined += 1;
        }
        self.slots.insert(done.slot, done.pipeline);
    }

    /// the pipeline a draw is drawn with: its translated pipeline when it is
    /// ready, else the interpreter's (asking for the translated one)
    pub fn pipeline(&mut self, s: &Shaded, interp: vk::Pipeline) -> vk::Pipeline {
        if !self.on {
            return interp;
        }
        while let Ok(done) = self.done.try_recv() {
            self.take(done);
        }
        let entry = s.shading.get(401).copied().unwrap_or(0);
        let slot = (Arc::as_ptr(&s.program) as usize, entry, interp);
        if let Some(made) = self.slots.get(&slot) {
            if probe_off("") {
                return interp;
            }
            return made.unwrap_or(interp);
        }
        let Some(&spec) = self.specs.get(&interp) else { return interp };
        let Some(jobs) = &self.jobs else { return interp };
        if self.keep.len() > 4096 && !self.keep.contains_key(&slot.0) {
            // not expected (programs are shared by content); a bound all the same
            return interp;
        }
        self.keep.entry(slot.0).or_insert_with(|| s.program.clone());
        if jobs.send(Job { program: s.program.clone(), entry, interp, spec }).is_err() {
            self.on = false;
            return interp;
        }
        self.slots.insert(slot, None);
        if self.wait {
            while let Ok(done) = self.done.recv() {
                let mine = done.slot == slot;
                self.take(done);
                if mine {
                    break;
                }
            }
            return self.slots.get(&slot).copied().flatten().unwrap_or(interp);
        }
        interp
    }

    /// the worker stopped and joined, and what it made destroyed (before the
    /// render passes and modules the pipelines were made with go)
    pub fn stop(&mut self, device: &ash::Device) {
        self.jobs = None;
        self.quit.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        while let Ok(done) = self.done.try_recv() {
            self.take(done);
        }
        let mut gone = std::collections::HashSet::new();
        for p in self.slots.values().flatten() {
            if gone.insert(*p) {
                unsafe { device.destroy_pipeline(*p, None) };
            }
        }
        self.slots.clear();
        if self.translated + self.declined > 0 {
            log::info!("introfps: {} draw setups drawn with translated vertex programs, {} left interpreted", self.translated, self.declined);
        }
    }
}

/// the worker: translates, compiles and makes pipelines, a job at a time
fn work(device: ash::Device, templates: Templates, make: Make, compile: Compile, inbox: mpsc::Receiver<Job>, outbox: mpsc::Sender<Done>, quit: Arc<std::sync::atomic::AtomicBool>) {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThread() -> isize;
            fn SetThreadPriority(thread: isize, priority: i32) -> i32;
        }
        // THREAD_PRIORITY_BELOW_NORMAL: it gives way to the game
        unsafe { SetThreadPriority(GetCurrentThread(), -1) };
    }
    let path = cache_path();
    let data = path.as_ref().and_then(|p| std::fs::read(p).ok()).filter(|d| d.len() < (256 << 20)).unwrap_or_default();
    let cache = unsafe { device.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default().initial_data(&data), None) }
        .or_else(|_| unsafe { device.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None) })
        .unwrap_or(vk::PipelineCache::null());
    // modules by (program address, entry, batch), and by their source, so
    // programs that translate the same share one
    let mut by_program: HashMap<(usize, u32, bool), Option<vk::ShaderModule>> = HashMap::new();
    let mut by_source: HashMap<String, Option<vk::ShaderModule>> = HashMap::new();
    let mut made: HashMap<(vk::ShaderModule, vk::Pipeline), vk::Pipeline> = HashMap::new();
    let mut dirty = false;
    let save = |cache: vk::PipelineCache| {
        let Some(path) = &path else { return };
        let Ok(data) = (unsafe { device.get_pipeline_cache_data(cache) }) else { return };
        let partial = path.with_extension(format!("{}.partial", std::process::id()));
        let ok = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&partial, &data)).and_then(|()| std::fs::rename(&partial, path));
        if ok.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
    };
    loop {
        let job = match inbox.recv_timeout(std::time::Duration::from_millis(1500)) {
            Ok(job) => job,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if dirty && cache != vk::PipelineCache::null() {
                    save(cache);
                    dirty = false;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        // the game is closing: what is still queued is not made
        if quit.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let started = std::time::Instant::now();
        let program_key = (Arc::as_ptr(&job.program) as usize, job.entry, job.spec.batch);
        let module = *by_program.entry(program_key).or_insert_with(|| {
            let text = match source(&templates, &job.program, job.entry, job.spec.batch) {
                Ok(text) => text,
                Err(why) => {
                    log::info!("introfps: a vertex program (entry {}) stays interpreted: {why}", job.entry);
                    return None;
                }
            };
            *by_source.entry(text).or_insert_with_key(|text| {
                let words = compile(text).inspect_err(|e| log::warn!("introfps: a translated vertex program does not compile, it stays interpreted: {e}")).ok()?;
                unsafe { device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None) }.ok()
            })
        });
        let pipeline = module.and_then(|module| {
            if let Some(&p) = made.get(&(module, job.interp)) {
                return Some(p);
            }
            let p = make(&device, cache, &job.spec, module).inspect_err(|e| log::warn!("introfps: a translated pipeline was not made: {e:?}")).ok()?;
            dirty = true;
            made.insert((module, job.interp), p);
            Some(p)
        });
        zakuro_gpu::smooth::since("vsprog", started, pipeline.is_some() as i64, 0.0);
        if outbox.send(Done { slot: (program_key.0, job.entry, job.interp), pipeline }).is_err() {
            break;
        }
    }
    if dirty && cache != vk::PipelineCache::null() {
        save(cache);
    }
    unsafe {
        for module in by_source.values().flatten() {
            device.destroy_shader_module(*module, None);
        }
        if cache != vk::PipelineCache::null() {
            device.destroy_pipeline_cache(cache, None);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn batch_reads_go_through_dd_uniform() {
        assert_eq!(super::batch_reads("a = floats[12] + floats[3].xyzw; b = uniform_at(4 + address.x);"), "a = dd_uniform(12) + dd_uniform(3).xyzw; b = uniform_at(4 + address.x);");
    }
}
