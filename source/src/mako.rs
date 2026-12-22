//! gfx-perf: optional MAKO Renderer frame generation (a Vulkan implicit
//! layer).
//!
//! MAKO ships as a Vulkan implicit layer (`libmako-render.so`, its manifest
//! under `share/mako-render/vulkan/implicit_layer.d` and the `mako-fg`
//! host and model under `lib/mako-fg`). The fork does not redistribute
//! those files (the layer is GPL-3.0-or-later and the FG model is
//! CC BY-NC 4.0): it wires up an installation the user supplies, before
//! the first Vulkan instance is made.
//!
//! Sources: `FATES_MAKO_DIR=<prefix>` (the unpacked MAKO Renderer archive or
//! install prefix), else a `mako/` folder beside the executable, else
//! `~/.local` (the installer's prefix). With `FATES_MAKO=1` an explicit
//! install that cannot be found is reported; without it, it is silently
//! skipped. `FATES_MAKO=0` or `DISABLE_MAKO=1` turns it off.
//!
//! Env set: `VK_IMPLICIT_LAYER_PATH` and `VK_INSTANCE_LAYERS` gain
//! `VK_LAYER_MAKO_render`, `ENABLE_MAKO=1`, and the environment profile
//! `MAKO_ENV=1`, `MAKO_FRAME_GENERATION_ENABLED=1`,
//! `MAKO_FRAME_GENERATION_PROVISIONED=1`, `MAKO_MULTIPLIER=2` (override
//! with `FATES_MAKO_MULTIPLIER`). `FATES_MAKO_OVERLAY=1` adds MAKO's
//! fps-only overlay, and `DISABLE_GAMESCOPE_WSI=1` avoids the Gamescope
//! WSI FIFO conflict MAKO's launcher warns about.

use std::path::{Path, PathBuf};

const LAYER: &str = "VK_LAYER_MAKO_render";

fn manifest_dir(prefix: &Path) -> Option<PathBuf> {
    for rel in ["share/mako-render/vulkan/implicit_layer.d", "share/vulkan/implicit_layer.d"] {
        let dir = prefix.join(rel);
        if dir.join("VkLayer_MAKO_render.json").is_file() {
            return Some(dir);
        }
    }
    None
}

fn find_prefix(exe_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("FATES_MAKO_DIR") {
        return Some(PathBuf::from(dir));
    }
    let mut candidates = Vec::new();
    if let Some(dir) = exe_dir {
        candidates.push(dir.join("mako"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local"));
    }
    candidates.into_iter().find(|p| manifest_dir(p).is_some())
}

fn prepend_path(name: &str, dir: &Path) {
    let first = dir.display().to_string();
    let mut parts = vec![first.clone()];
    if let Ok(old) = std::env::var(name) {
        for p in old.split(':').filter(|s| !s.is_empty()) {
            if p != first {
                parts.push(p.to_string());
            }
        }
    }
    std::env::set_var(name, parts.join(":"));
}

fn set_default(name: &str, value: &str) {
    if std::env::var_os(name).is_none() {
        std::env::set_var(name, value);
    }
}

/// Sets the MAKO layer's environment before any Vulkan call, when an
/// installation is found and the user has not turned it off.
pub fn enable_if_available() {
    let off = |name: &str| std::env::var(name).is_ok_and(|v| v == "0");
    if off("FATES_MAKO") || std::env::var("DISABLE_MAKO").is_ok_and(|v| v == "1") {
        return;
    }
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let explicit = std::env::var("FATES_MAKO").is_ok_and(|v| v == "1");
    let Some(prefix) = find_prefix(exe_dir.as_deref()) else {
        if explicit {
            eprintln!("mako: FATES_MAKO=1 but no MAKO Renderer install found (set FATES_MAKO_DIR)");
        }
        return;
    };
    let Some(manifest) = manifest_dir(&prefix) else {
        if explicit {
            eprintln!("mako: no VkLayer_MAKO_render.json under {}", prefix.display());
        }
        return;
    };
    if !prefix.join("lib/libmako-render.so").is_file() {
        if explicit {
            eprintln!("mako: {} is missing", prefix.join("lib/libmako-render.so").display());
        }
        return;
    }
    prepend_path("VK_IMPLICIT_LAYER_PATH", &manifest);
    let mut layers = vec![LAYER.to_string()];
    if let Ok(old) = std::env::var("VK_INSTANCE_LAYERS") {
        for l in old.split(':').filter(|s| !s.is_empty()) {
            if l != LAYER {
                layers.push(l.to_string());
            }
        }
    }
    std::env::set_var("VK_INSTANCE_LAYERS", layers.join(":"));
    std::env::set_var("ENABLE_MAKO", "1");
    set_default("MAKO_ENV", "1");
    set_default("MAKO_FRAME_GENERATION_ENABLED", "1");
    set_default("MAKO_FRAME_GENERATION_PROVISIONED", "1");
    let multiplier = std::env::var("FATES_MAKO_MULTIPLIER").unwrap_or_else(|_| "2".to_string());
    set_default("MAKO_MULTIPLIER", &multiplier);
    if std::env::var("FATES_MAKO_OVERLAY").is_ok_and(|v| v == "1") {
        set_default("MAKO_OVERLAY", "1");
        set_default("MAKO_OVERLAY_STYLE", "fps-only");
        set_default("MAKO_MANGOHUD_REAL_FRAMES", "1");
    }
    set_default("DISABLE_GAMESCOPE_WSI", "1");
    eprintln!("mako: frame generation layer enabled from {} (x{multiplier})", prefix.display());
}

#[cfg(test)]
mod tests {
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("haiku-mako-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn manifest_dir_finds_the_archive_layout() {
        let dir = scratch("layout");
        let prefix = dir.join("mako");
        let manifest = prefix.join("share/mako-render/vulkan/implicit_layer.d");
        std::fs::create_dir_all(&manifest).unwrap();
        std::fs::write(manifest.join("VkLayer_MAKO_render.json"), b"{}").unwrap();
        assert_eq!(super::manifest_dir(&prefix), Some(manifest));
        assert_eq!(super::manifest_dir(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
