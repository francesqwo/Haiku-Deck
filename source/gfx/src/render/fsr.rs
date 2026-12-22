//! gfx-perf: FSR 1.0 (AMD, MIT license) upscale — a display rendered at a
//! fraction of its size is upscaled into its present image with EASU +
//! RCAS. FATES_GFX_FSR=<scale 1.25..4> turns it on for display 0's
//! presented frames (2 = half each side / 426x240, 1.5 = quality / 569x320,
//! 1.33 = 640x360); unset or 0 turns it off. FATES_GFX_FSR_SHARP sets RCAS
//! sharpness 0..1 (default 0.4).

use ash::vk;
use std::collections::HashMap;

use super::{glsl_to_spirv, vkerr, Image, Renderer};

pub const EASU_GLSL: &str = include_str!("fsr_easu.frag");
pub const RCAS_GLSL: &str = include_str!("fsr_rcas.frag");

const VERT_GLSL: &str = r#"#version 450
void main() {
    vec2 p = vec2(float((gl_VertexIndex << 1) & 2), float(gl_VertexIndex & 2));
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
"#;

/// FATES_GFX_FSR=<scale>: render display 0 at 1/scale of its size and
/// upscale with FSR 1.0 when the frame is presented (2 = 2x each side,
/// 1.5 = 1.5x quality, 1.33 = 640x360). Off unless set; fractional scales
/// from 1.25 to 4 are accepted, 0 and out-of-range values are off.
pub(crate) fn parse(s: &str) -> Option<f32> {
    let v: f32 = s.trim().parse().ok()?;
    (v.is_finite() && (1.25..=4.0).contains(&v)).then_some(v)
}

pub fn scale() -> Option<f32> {
    static ON: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::perf::var("FATES_GFX_FSR").ok().as_deref().and_then(parse))
}

/// RCAS sharpness, 0..1 (FATES_GFX_FSR_SHARP, default 0.4).
fn sharpness() -> f32 {
    static S: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *S.get_or_init(|| crate::perf::var("FATES_GFX_FSR_SHARP").ok().and_then(|v| v.parse().ok()).unwrap_or(0.4f32))
}

pub struct Fsr {
    set_layout: vk::DescriptorSetLayout,
    layout: vk::PipelineLayout,
    pass: vk::RenderPass,
    pool: vk::DescriptorPool,
    vert: vk::ShaderModule,
    easu: vk::ShaderModule,
    rcas: vk::ShaderModule,
    easu_pipe: vk::Pipeline,
    rcas_pipe: vk::Pipeline,
    sampler: vk::Sampler,
    /// EASU's output at present size, per display: (image, framebuffer, w, h)
    mid: [Option<(Image, vk::Framebuffer, u32, u32)>; 2],
    /// framebuffers into the rotating present images, by view
    present_fbs: HashMap<vk::ImageView, vk::Framebuffer>,
    size: (u32, u32),
}

impl Fsr {
    pub fn new(r: &mut Renderer) -> Result<Fsr, String> {
        let set_layout = unsafe {
            r.device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&[
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(0)
                        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::FRAGMENT),
                    vk::DescriptorSetLayoutBinding::default()
                        .binding(1)
                        .descriptor_type(vk::DescriptorType::SAMPLER)
                        .descriptor_count(1)
                        .stage_flags(vk::ShaderStageFlags::FRAGMENT),
                ]),
                None,
            )
        }
        .map_err(vkerr("fsr set layout"))?;
        let push = [vk::PushConstantRange::default().stage_flags(vk::ShaderStageFlags::FRAGMENT).offset(0).size(16)];
        let layout = unsafe {
            r.device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&[set_layout]).push_constant_ranges(&push),
                None,
            )
        }
        .map_err(vkerr("fsr layout"))?;
        let pool = unsafe {
            r.device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default().max_sets(8).pool_sizes(&[
                    vk::DescriptorPoolSize::default().ty(vk::DescriptorType::SAMPLED_IMAGE).descriptor_count(8),
                    vk::DescriptorPoolSize::default().ty(vk::DescriptorType::SAMPLER).descriptor_count(8),
                ]),
                None,
            )
        }
        .map_err(vkerr("fsr pool"))?;
        // one color attachment, every pixel overwritten by the full-screen triangle
        let attachments = [vk::AttachmentDescription::default()
            .format(vk::Format::R8G8B8A8_UNORM)
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::STORE)
            .initial_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .final_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
        let color_ref = [vk::AttachmentReference::default().attachment(0).layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
        let subpass = [vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color_ref)];
        let pass = unsafe {
            r.device.create_render_pass(&vk::RenderPassCreateInfo::default().attachments(&attachments).subpasses(&subpass), None)
        }
        .map_err(vkerr("fsr pass"))?;
        let vert_code = glsl_to_spirv(VERT_GLSL, naga::ShaderStage::Vertex)?;
        let easu_code = glsl_to_spirv(EASU_GLSL, naga::ShaderStage::Fragment)?;
        let rcas_code = glsl_to_spirv(RCAS_GLSL, naga::ShaderStage::Fragment)?;
        let mk = |code: &[u32], name: &str| -> Result<vk::ShaderModule, String> {
            unsafe { r.device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(code), None) }
                .map_err(|e| format!("{name}: {e:?}"))
        };
        let vert = mk(&vert_code, "fsr vert")?;
        let easu = mk(&easu_code, "fsr easu")?;
        let rcas = mk(&rcas_code, "fsr rcas")?;
        let sampler = r.sampler(crate::prim::Sampling { wrap: 0, wrap_t: 0, sharp: false, linear_mag: true, linear_min: true })?;
        let pipe = |r: &Renderer, fs: vk::ShaderModule, name: &str| -> Result<vk::Pipeline, String> {
            let stages = [
                vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(vert).name(c"main"),
                vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(fs).name(c"main"),
            ];
            let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
            let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_LIST);
            let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
            let raster = vk::PipelineRasterizationStateCreateInfo::default()
                .polygon_mode(vk::PolygonMode::FILL)
                .cull_mode(vk::CullModeFlags::NONE)
                .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
                .line_width(1.0);
            let multisample = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
            let depth = vk::PipelineDepthStencilStateCreateInfo::default();
            let blend_att = [vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(false)
                .color_write_mask(vk::ColorComponentFlags::RGBA)];
            let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_att);
            let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
            let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
            let info = [vk::GraphicsPipelineCreateInfo::default()
                .stages(&stages)
                .vertex_input_state(&vertex_input)
                .input_assembly_state(&assembly)
                .viewport_state(&viewport)
                .rasterization_state(&raster)
                .multisample_state(&multisample)
                .depth_stencil_state(&depth)
                .color_blend_state(&blend)
                .dynamic_state(&dynamic)
                .layout(layout)
                .render_pass(pass)];
            unsafe { r.device.create_graphics_pipelines(vk::PipelineCache::null(), &info, None) }
                .map_err(|(_, e)| format!("fsr pipeline {name}: {e:?}"))
                .map(|v| v[0])
        };
        let easu_pipe = pipe(r, easu, "easu")?;
        let rcas_pipe = pipe(r, rcas, "rcas")?;
        Ok(Fsr {
            set_layout,
            layout,
            pass,
            pool,
            vert,
            easu,
            rcas,
            easu_pipe,
            rcas_pipe,
            sampler,
            mid: [None, None],
            present_fbs: HashMap::new(),
            size: (0, 0),
        })
    }

    /// Upscale the low-res render target (`src_image`/`src_view`, in
    /// SHADER_READ_ONLY_OPTIMAL) into display `disp`'s present image at
    /// dst_w x dst_h, leaving that image in GENERAL for the presenter.
    /// Returns the present image and view.
    pub fn upscale(
        &mut self,
        r: &mut Renderer,
        disp: usize,
        src_image: vk::Image,
        src_view: vk::ImageView,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<(vk::Image, vk::ImageView), String> {
        // a new present size: drop the framebuffers into the old present
        // images before present_image recreates them, and remake the mid image
        if self.size != (dst_w, dst_h) {
            let _ = zakuro_gpu::wait_idle(&r.device);
            for (_, fb) in self.present_fbs.drain() {
                unsafe { r.device.destroy_framebuffer(fb, None) };
            }
            for m in self.mid.iter_mut() {
                if let Some((img, fb, _, _)) = m.take() {
                    unsafe { r.device.destroy_framebuffer(fb, None) };
                    r.destroy_image(&img);
                }
            }
            self.size = (dst_w, dst_h);
        }
        let (present_image, present_view) = r.present_image(disp, dst_w, dst_h)?;

        // the mid image at present size
        let mid_ok = self.mid[disp].as_ref().is_some_and(|(_, _, w, h)| (*w, *h) == (dst_w, dst_h));
        if !mid_ok {
            if let Some((img, fb, _, _)) = self.mid[disp].take() {
                let _ = zakuro_gpu::wait_idle(&r.device);
                unsafe { r.device.destroy_framebuffer(fb, None) };
                r.destroy_image(&img);
            }
            let img = r.image(
                dst_w,
                dst_h,
                vk::Format::R8G8B8A8_UNORM,
                vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
                vk::ImageAspectFlags::COLOR,
            )?;
            let fb = unsafe {
                r.device.create_framebuffer(
                    &vk::FramebufferCreateInfo::default()
                        .render_pass(self.pass)
                        .attachments(&[img.view])
                        .width(dst_w)
                        .height(dst_h)
                        .layers(1),
                    None,
                )
            }
            .map_err(vkerr("fsr mid framebuffer"))?;
            self.mid[disp] = Some((img, fb, dst_w, dst_h));
        }
        let (mid_img, mid_fb, _, _) = self.mid[disp].as_ref().unwrap();
        let (mid_image, mid_view, mid_fb) = (mid_img.image, mid_img.view, *mid_fb);

        // the present image's framebuffer, cached by view
        let present_fb = match self.present_fbs.get(&present_view) {
            Some(&fb) => fb,
            None => {
                let fb = unsafe {
                    r.device.create_framebuffer(
                        &vk::FramebufferCreateInfo::default()
                            .render_pass(self.pass)
                            .attachments(&[present_view])
                            .width(dst_w)
                            .height(dst_h)
                            .layers(1),
                        None,
                    )
                }
                .map_err(vkerr("fsr present framebuffer"))?;
                self.present_fbs.insert(present_view, fb);
                fb
            }
        };

        // descriptor sets for the two passes; the pool is reset each frame —
        // the previous frame's commands have settled by now, as the main
        // path's own pool reset relies on
        unsafe { r.device.reset_descriptor_pool(self.pool, vk::DescriptorPoolResetFlags::empty()) }.map_err(vkerr("fsr pool reset"))?;
        let mk_set = |r: &Renderer, view: vk::ImageView| -> Result<vk::DescriptorSet, String> {
            let set = unsafe {
                r.device.allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default().descriptor_pool(self.pool).set_layouts(&[self.set_layout]),
                )
            }
            .map_err(vkerr("fsr set"))?[0];
            // the shaders declare the texture and the sampler on separate
            // bindings (naga cannot parse a combined sampler2D)
            let image_info = [vk::DescriptorImageInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let sampler_info = [vk::DescriptorImageInfo::default().sampler(self.sampler)];
            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(&image_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::SAMPLER)
                    .image_info(&sampler_info),
            ];
            unsafe { r.device.update_descriptor_sets(&writes, &[]) };
            Ok(set)
        };
        let easu_set = mk_set(r, src_view)?;
        let rcas_set = mk_set(r, mid_view)?;

        let c = r.commands;
        let area = |w: u32, h: u32| vk::Rect2D { offset: vk::Offset2D { x: 0, y: 0 }, extent: vk::Extent2D { width: w, height: h } };
        let viewport = |w: u32, h: u32| vk::Viewport { x: 0.0, y: 0.0, width: w as f32, height: h as f32, min_depth: 0.0, max_depth: 1.0 };
        let push = |vals: [f32; 4]| -> Vec<u8> { vals.iter().flat_map(|v| v.to_le_bytes()).collect() };
        let pass = |r: &Renderer,
                    fb: vk::Framebuffer,
                    pipe: vk::Pipeline,
                    set: vk::DescriptorSet,
                    pc: &[u8]| {
            unsafe {
                r.device.cmd_begin_render_pass(
                    c,
                    &vk::RenderPassBeginInfo::default()
                        .render_pass(self.pass)
                        .framebuffer(fb)
                        .render_area(area(dst_w, dst_h)),
                    vk::SubpassContents::INLINE,
                );
                r.device.cmd_bind_pipeline(c, vk::PipelineBindPoint::GRAPHICS, pipe);
                r.device.cmd_bind_descriptor_sets(c, vk::PipelineBindPoint::GRAPHICS, self.layout, 0, &[set], &[]);
                r.device.cmd_push_constants(c, self.layout, vk::ShaderStageFlags::FRAGMENT, 0, pc);
                r.device.cmd_set_viewport(c, 0, &[viewport(dst_w, dst_h)]);
                r.device.cmd_set_scissor(c, 0, &[area(dst_w, dst_h)]);
                r.device.cmd_draw(c, 3, 1, 0, 0);
                r.device.cmd_end_render_pass(c);
            }
        };

        // EASU: the low-res target -> mid, at present size. The mid image's
        // previous content is discarded: every pixel is overwritten.
        r.barrier(mid_image, vk::ImageAspectFlags::COLOR, vk::ImageLayout::UNDEFINED, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        let pc = push([src_w as f32, src_h as f32, dst_w as f32, dst_h as f32]);
        pass(r, mid_fb, self.easu_pipe, easu_set, &pc);
        r.barrier(mid_image, vk::ImageAspectFlags::COLOR, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);

        // RCAS: mid -> the present image, which the presenter then samples
        r.barrier(present_image, vk::ImageAspectFlags::COLOR, vk::ImageLayout::UNDEFINED, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        let pc = push([dst_w as f32, dst_h as f32, sharpness(), 0.0]);
        pass(r, present_fb, self.rcas_pipe, rcas_set, &pc);
        r.barrier(present_image, vk::ImageAspectFlags::COLOR, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::ImageLayout::GENERAL);
        let _ = src_image; // the layout transition happened in render()
        Ok((present_image, present_view))
    }

    /// Destroy everything but the sampler (the renderer's cache owns it).
    pub fn destroy(&mut self, r: &Renderer) {
        unsafe {
            for (_, fb) in self.present_fbs.drain() {
                r.device.destroy_framebuffer(fb, None);
            }
            for m in self.mid.iter_mut() {
                if let Some((img, fb, _, _)) = m.take() {
                    r.device.destroy_framebuffer(fb, None);
                    r.destroy_image(&img);
                }
            }
            r.device.destroy_pipeline(self.easu_pipe, None);
            r.device.destroy_pipeline(self.rcas_pipe, None);
            r.device.destroy_shader_module(self.vert, None);
            r.device.destroy_shader_module(self.easu, None);
            r.device.destroy_shader_module(self.rcas, None);
            r.device.destroy_render_pass(self.pass, None);
            r.device.destroy_pipeline_layout(self.layout, None);
            r.device.destroy_descriptor_set_layout(self.set_layout, None);
            r.device.destroy_descriptor_pool(self.pool, None);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_fsr_shaders_compile() {
        for (name, src) in [("easu", super::EASU_GLSL), ("rcas", super::RCAS_GLSL)] {
            super::glsl_to_spirv(src, naga::ShaderStage::Fragment).unwrap_or_else(|e| panic!("fsr {name}: {e}"));
        }
        super::glsl_to_spirv(super::VERT_GLSL, naga::ShaderStage::Vertex).expect("fsr vert");
    }

    #[test]
    fn the_scale_setting_parses() {
        assert_eq!(super::parse("2"), Some(2.0));
        assert_eq!(super::parse("1.5"), Some(1.5));
        assert_eq!(super::parse("1.33"), Some(1.33));
        assert_eq!(super::parse("4"), Some(4.0));
        assert_eq!(super::parse("1.0"), None);
        assert_eq!(super::parse("0"), None);
        assert_eq!(super::parse("5"), None);
        assert_eq!(super::parse("off"), None);
        assert_eq!(super::parse(""), None);
    }
}
