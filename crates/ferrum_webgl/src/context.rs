//! Complete Programmable 3D WebGL 1.0 & WebGL 2.0 Pipeline (`WebGlContext`).
//!
//! Implements VBOs, IBOs, VAOs, Shaders, Programs, Uniforms, 2D Textures, Offscreen FBOs,
//! Near-Plane Homogeneous Clipping, Face Culling, Perspective-Correct Barycentric
//! Rasterization (`1/w`), Z-Buffer Depth Testing, Scissor, and Configurable Alpha Blending.

use crate::constants::*;
use crate::glsl::*;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct GlBuffer {
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
pub struct VertexAttribBinding {
    pub enabled: bool,
    pub buffer: Option<u32>,
    pub size: u8,
    pub comp_type: u32,
    pub normalized: bool,
    pub stride: usize,
    pub offset: usize,
    pub divisor: u32,
}

impl Default for VertexAttribBinding {
    fn default() -> Self {
        Self {
            enabled: false,
            buffer: None,
            size: 4,
            comp_type: FLOAT,
            normalized: false,
            stride: 0,
            offset: 0,
            divisor: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct VertexArrayObject {
    pub attribs: [VertexAttribBinding; 16],
    pub element_array_buffer: Option<u32>,
}

impl Default for VertexArrayObject {
    fn default() -> Self {
        Self {
            attribs: [VertexAttribBinding::default(); 16],
            element_array_buffer: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GlShaderObj {
    pub stage: ShaderStage,
    pub source: String,
    pub compiled: Option<CompiledShader>,
    pub info_log: String,
}

#[derive(Debug, Clone)]
pub struct VaryingLink {
    pub vs_reg: u16,
    pub fs_reg: u16,
    pub ty: GlslType,
}

#[derive(Debug, Clone)]
pub struct UniformSlot {
    pub name: String,
    pub ty: GlslType,
    pub vs_reg: Option<u16>,
    pub fs_reg: Option<u16>,
    pub value: GlslVal,
}

#[derive(Debug, Clone)]
pub struct GlProgramObj {
    pub vs_id: Option<u32>,
    pub fs_id: Option<u32>,
    pub linked: bool,
    pub info_log: String,
    pub vs: Option<CompiledShader>,
    pub fs: Option<CompiledShader>,
    pub attrib_locations: HashMap<String, u32>,
    pub bound_attrib_overrides: HashMap<String, u32>,
    pub attrib_vs_regs: Vec<(u32, u16, GlslType)>,
    pub uniforms: Vec<UniformSlot>,
    pub varyings: Vec<VaryingLink>,
}

#[derive(Debug, Clone)]
pub struct GlTextureObj {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub wrap_s: u32,
    pub wrap_t: u32,
    pub min_filter: u32,
    pub mag_filter: u32,
}

impl Default for GlTextureObj {
    fn default() -> Self {
        Self {
            width: 1,
            height: 1,
            rgba: vec![255, 255, 255, 255],
            wrap_s: REPEAT,
            wrap_t: REPEAT,
            min_filter: LINEAR,
            mag_filter: LINEAR,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GlRenderbufferObj {
    pub width: u32,
    pub height: u32,
    pub depth: Vec<f32>,
}

#[derive(Debug, Clone, Default)]
pub struct GlFramebufferObj {
    pub color_tex: Option<u32>,
    pub depth_rb: Option<u32>,
}

pub struct WebGlContext {
    pub width: u32,
    pub height: u32,
    /// Top-down `[R, G, B, A]` canvas framebuffer (`width * height * 4` bytes) ready for compositing!
    pub color_buffer: Vec<u8>,
    pub depth_buffer: Vec<f32>,

    next_id: u32,
    pub buffers: HashMap<u32, GlBuffer>,
    pub vaos: HashMap<u32, VertexArrayObject>,
    pub shaders: HashMap<u32, GlShaderObj>,
    pub programs: HashMap<u32, GlProgramObj>,
    pub textures: HashMap<u32, GlTextureObj>,
    pub renderbuffers: HashMap<u32, GlRenderbufferObj>,
    pub framebuffers: HashMap<u32, GlFramebufferObj>,

    pub bound_array_buffer: Option<u32>,
    pub bound_vao: u32,
    pub generic_attribs: [[f32; 4]; 16],
    pub current_program: Option<u32>,
    pub active_tex_unit: usize,
    pub tex_units_2d: [Option<u32>; 32],
    pub bound_framebuffer: Option<u32>,
    pub bound_renderbuffer: Option<u32>,

    pub viewport: [i32; 4],
    pub scissor: [i32; 4],
    pub scissor_test: bool,
    pub clear_color: [f32; 4],
    pub clear_depth: f32,
    pub depth_test: bool,
    pub depth_func: u32,
    pub depth_mask: bool,
    pub cull_face: bool,
    pub cull_mode: u32,
    pub front_face: u32,
    pub blend: bool,
    pub blend_src_rgb: u32,
    pub blend_dst_rgb: u32,
    pub blend_src_a: u32,
    pub blend_dst_a: u32,
    pub blend_eq: u32,
    pub color_mask: [bool; 4],
    pub unpack_flip_y: bool,
    pub unpack_premultiply_alpha: bool,
    pub last_error: u32,
}

impl WebGlContext {
    pub fn new(width: u32, height: u32) -> Self {
        let w = width.clamp(1, 4096);
        let h = height.clamp(1, 4096);
        let mut vaos = HashMap::new();
        vaos.insert(0, VertexArrayObject::default());

        Self {
            width: w,
            height: h,
            color_buffer: vec![0; (w as usize) * (h as usize) * 4],
            depth_buffer: vec![1.0; (w as usize) * (h as usize)],
            next_id: 1,
            buffers: HashMap::new(),
            vaos,
            shaders: HashMap::new(),
            programs: HashMap::new(),
            textures: HashMap::new(),
            renderbuffers: HashMap::new(),
            framebuffers: HashMap::new(),
            bound_array_buffer: None,
            bound_vao: 0,
            generic_attribs: [[0.0, 0.0, 0.0, 1.0]; 16],
            current_program: None,
            active_tex_unit: 0,
            tex_units_2d: [None; 32],
            bound_framebuffer: None,
            bound_renderbuffer: None,
            viewport: [0, 0, w as i32, h as i32],
            scissor: [0, 0, w as i32, h as i32],
            scissor_test: false,
            clear_color: [0.0, 0.0, 0.0, 0.0],
            clear_depth: 1.0,
            depth_test: false,
            depth_func: LESS,
            depth_mask: true,
            cull_face: false,
            cull_mode: BACK,
            front_face: CCW,
            blend: false,
            blend_src_rgb: ONE,
            blend_dst_rgb: ZERO,
            blend_src_a: ONE,
            blend_dst_a: ZERO,
            blend_eq: FUNC_ADD,
            color_mask: [true; 4],
            unpack_flip_y: false,
            unpack_premultiply_alpha: false,
            last_error: NO_ERROR,
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let w = width.clamp(1, 4096);
        let h = height.clamp(1, 4096);
        self.width = w;
        self.height = h;
        // The HTML attribute setter replaces the drawing buffer, even if
        // the dimensions are unchanged. No old pixels may survive a reset.
        self.color_buffer = vec![0; w as usize * h as usize * 4];
        self.depth_buffer = vec![1.; w as usize * h as usize];
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    // --- State Management ---

    pub fn viewport(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.viewport = [x, y, w.max(0), h.max(0)];
    }

    pub fn scissor(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.scissor = [x, y, w.max(0), h.max(0)];
    }

    pub fn clear_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.clear_color = [
            r.clamp(0.0, 1.0),
            g.clamp(0.0, 1.0),
            b.clamp(0.0, 1.0),
            a.clamp(0.0, 1.0),
        ];
    }

    pub fn clear_depth(&mut self, d: f32) {
        self.clear_depth = d.clamp(0.0, 1.0);
    }

    pub fn enable(&mut self, cap: u32) {
        self.set_cap(cap, true);
    }

    pub fn disable(&mut self, cap: u32) {
        self.set_cap(cap, false);
    }

    fn set_cap(&mut self, cap: u32, on: bool) {
        match cap {
            DEPTH_TEST => self.depth_test = on,
            CULL_FACE => self.cull_face = on,
            BLEND => self.blend = on,
            SCISSOR_TEST => self.scissor_test = on,
            _ => {}
        }
    }

    pub fn clear(&mut self, mask: u32) {
        let (target_w, target_h) = self.current_target_size();
        let (x0, y0, x1, y1) = self.effective_clip_bounds(target_w, target_h);

        let cr = (self.clear_color[0] * 255.0).round() as u8;
        let cg = (self.clear_color[1] * 255.0).round() as u8;
        let cb = (self.clear_color[2] * 255.0).round() as u8;
        let ca = (self.clear_color[3] * 255.0).round() as u8;
        let cd = self.clear_depth;

        if let Some(fbo_id) = self.bound_framebuffer {
            let fbo = self.framebuffers.get(&fbo_id).cloned().unwrap_or_default();
            if (mask & COLOR_BUFFER_BIT) != 0 {
                if let Some(tid) = fbo.color_tex {
                    if let Some(tex) = self.textures.get_mut(&tid) {
                        clear_rgba_rect(&mut tex.rgba, tex.width, x0, y0, x1, y1, [cr, cg, cb, ca], self.color_mask);
                    }
                }
            }
            if (mask & DEPTH_BUFFER_BIT) != 0 && self.depth_mask {
                if let Some(rbid) = fbo.depth_rb {
                    if let Some(rb) = self.renderbuffers.get_mut(&rbid) {
                        clear_depth_rect(&mut rb.depth, rb.width, x0, y0, x1, y1, cd);
                    }
                }
            }
        } else {
            if (mask & COLOR_BUFFER_BIT) != 0 {
                clear_rgba_rect(
                    &mut self.color_buffer,
                    self.width,
                    x0,
                    y0,
                    x1,
                    y1,
                    [cr, cg, cb, ca],
                    self.color_mask,
                );
            }
            if (mask & DEPTH_BUFFER_BIT) != 0 && self.depth_mask {
                clear_depth_rect(&mut self.depth_buffer, self.width, x0, y0, x1, y1, cd);
            }
        }
    }

    // --- Buffers & VAOs ---

    pub fn create_buffer(&mut self) -> u32 {
        let id = self.alloc_id();
        self.buffers.insert(id, GlBuffer { data: Vec::new() });
        id
    }

    pub fn delete_buffer(&mut self, id: u32) {
        self.buffers.remove(&id);
    }

    pub fn bind_buffer(&mut self, target: u32, id: Option<u32>) {
        match target {
            ARRAY_BUFFER => self.bound_array_buffer = id,
            ELEMENT_ARRAY_BUFFER => {
                if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
                    vao.element_array_buffer = id;
                }
            }
            _ => self.last_error = INVALID_ENUM,
        }
    }

    pub fn buffer_data(&mut self, target: u32, data: &[u8]) {
        let bid = match target {
            ARRAY_BUFFER => self.bound_array_buffer,
            ELEMENT_ARRAY_BUFFER => self
                .vaos
                .get(&self.bound_vao)
                .and_then(|v| v.element_array_buffer),
            _ => None,
        };
        if let Some(id) = bid {
            if let Some(buf) = self.buffers.get_mut(&id) {
                buf.data.clear();
                buf.data.extend_from_slice(data);
            }
        }
    }

    pub fn buffer_sub_data(&mut self, target: u32, offset: usize, data: &[u8]) {
        let bid = match target {
            ARRAY_BUFFER => self.bound_array_buffer,
            ELEMENT_ARRAY_BUFFER => self
                .vaos
                .get(&self.bound_vao)
                .and_then(|v| v.element_array_buffer),
            _ => None,
        };
        if let Some(id) = bid {
            if let Some(buf) = self.buffers.get_mut(&id) {
                if offset + data.len() <= buf.data.len() {
                    buf.data[offset..offset + data.len()].copy_from_slice(data);
                }
            }
        }
    }

    pub fn create_vertex_array(&mut self) -> u32 {
        let id = self.alloc_id();
        self.vaos.insert(id, VertexArrayObject::default());
        id
    }

    pub fn bind_vertex_array(&mut self, id: Option<u32>) {
        self.bound_vao = id.unwrap_or(0);
    }

    pub fn enable_vertex_attrib_array(&mut self, index: u32) {
        if index < 16 {
            if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
                vao.attribs[index as usize].enabled = true;
            }
        }
    }

    pub fn disable_vertex_attrib_array(&mut self, index: u32) {
        if index < 16 {
            if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
                vao.attribs[index as usize].enabled = false;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn vertex_attrib_pointer(
        &mut self,
        index: u32,
        size: i32,
        comp_type: u32,
        normalized: bool,
        stride: i32,
        offset: usize,
    ) {
        if index < 16 {
            let arr_buf = self.bound_array_buffer;
            if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
                let att = &mut vao.attribs[index as usize];
                att.buffer = arr_buf;
                att.size = size.clamp(1, 4) as u8;
                att.comp_type = comp_type;
                att.normalized = normalized;
                att.stride = stride.max(0) as usize;
                att.offset = offset;
            }
        }
    }

    pub fn vertex_attrib_divisor(&mut self, index: u32, divisor: u32) {
        if index < 16 {
            if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
                vao.attribs[index as usize].divisor = divisor;
            }
        }
    }

    // --- Shaders & Programs ---

    pub fn create_shader(&mut self, shader_type: u32) -> Option<u32> {
        let stage = match shader_type {
            VERTEX_SHADER => ShaderStage::Vertex,
            FRAGMENT_SHADER => ShaderStage::Fragment,
            _ => {
                self.last_error = INVALID_ENUM;
                return None;
            }
        };
        let id = self.alloc_id();
        self.shaders.insert(
            id,
            GlShaderObj {
                stage,
                source: String::new(),
                compiled: None,
                info_log: String::new(),
            },
        );
        Some(id)
    }

    pub fn shader_source(&mut self, shader_id: u32, source: &str) {
        if let Some(sh) = self.shaders.get_mut(&shader_id) {
            sh.source = source.to_owned();
        }
    }

    pub fn compile_shader(&mut self, shader_id: u32) -> bool {
        let Some(sh) = self.shaders.get_mut(&shader_id) else {
            return false;
        };
        match compile_glsl(&sh.source, sh.stage) {
            Ok(c) => {
                sh.compiled = Some(c);
                sh.info_log.clear();
                true
            }
            Err(err) => {
                sh.compiled = None;
                sh.info_log = err;
                false
            }
        }
    }

    pub fn create_program(&mut self) -> u32 {
        let id = self.alloc_id();
        self.programs.insert(
            id,
            GlProgramObj {
                vs_id: None,
                fs_id: None,
                linked: false,
                info_log: String::new(),
                vs: None,
                fs: None,
                attrib_locations: HashMap::new(),
                bound_attrib_overrides: HashMap::new(),
                attrib_vs_regs: Vec::new(),
                uniforms: Vec::new(),
                varyings: Vec::new(),
            },
        );
        id
    }

    pub fn attach_shader(&mut self, prog_id: u32, shader_id: u32) {
        let Some(stage) = self.shaders.get(&shader_id).map(|s| s.stage) else {
            return;
        };
        if let Some(prog) = self.programs.get_mut(&prog_id) {
            match stage {
                ShaderStage::Vertex => prog.vs_id = Some(shader_id),
                ShaderStage::Fragment => prog.fs_id = Some(shader_id),
            }
        }
    }

    pub fn bind_attrib_location(&mut self, prog_id: u32, index: u32, name: &str) {
        if index < 16 {
            if let Some(prog) = self.programs.get_mut(&prog_id) {
                prog.bound_attrib_overrides.insert(name.to_owned(), index);
            }
        }
    }

    pub fn link_program(&mut self, prog_id: u32) -> bool {
        let (vs_opt, fs_opt) = {
            let Some(prog) = self.programs.get(&prog_id) else {
                return false;
            };
            let vs = prog
                .vs_id
                .and_then(|id| self.shaders.get(&id))
                .and_then(|s| s.compiled.clone());
            let fs = prog
                .fs_id
                .and_then(|id| self.shaders.get(&id))
                .and_then(|s| s.compiled.clone());
            (vs, fs)
        };

        let Some(prog) = self.programs.get_mut(&prog_id) else {
            return false;
        };
        let (Some(vs), Some(fs)) = (vs_opt, fs_opt) else {
            prog.linked = false;
            prog.info_log = String::from("Missing compiled vertex or fragment shader");
            return false;
        };

        // 1. Assign attribute locations (`0..16`)
        let mut attrib_locations = HashMap::new();
        let mut attrib_vs_regs = Vec::new();
        let mut used_locs = [false; 16];

        for att in &vs.attributes {
            if let Some(&loc) = prog
                .bound_attrib_overrides
                .get(&att.name)
                .or(att.location.as_ref())
            {
                if (loc as usize) < 16 {
                    used_locs[loc as usize] = true;
                    attrib_locations.insert(att.name.clone(), loc);
                    attrib_vs_regs.push((loc, att.reg, att.ty));
                }
            }
        }
        for att in &vs.attributes {
            if !attrib_locations.contains_key(&att.name) {
                if let Some(free) = used_locs.iter().position(|&u| !u) {
                    used_locs[free] = true;
                    let loc = free as u32;
                    attrib_locations.insert(att.name.clone(), loc);
                    attrib_vs_regs.push((loc, att.reg, att.ty));
                }
            }
        }

        // 2. Merge VS & FS uniforms
        let mut uniforms: Vec<UniformSlot> = Vec::new();
        for u in &vs.uniforms {
            uniforms.push(UniformSlot {
                name: u.name.clone(),
                ty: u.ty,
                vs_reg: Some(u.reg),
                fs_reg: None,
                value: GlslVal::default_for(u.ty),
            });
        }
        for u in &fs.uniforms {
            if let Some(existing) = uniforms.iter_mut().find(|x| x.name == u.name) {
                existing.fs_reg = Some(u.reg);
            } else {
                uniforms.push(UniformSlot {
                    name: u.name.clone(),
                    ty: u.ty,
                    vs_reg: None,
                    fs_reg: Some(u.reg),
                    value: GlslVal::default_for(u.ty),
                });
            }
        }

        // 3. Link matching VS -> FS varyings
        let mut varyings = Vec::new();
        for fv in &fs.varyings {
            if let Some(vv) = vs.varyings.iter().find(|v| v.name == fv.name) {
                varyings.push(VaryingLink {
                    vs_reg: vv.reg,
                    fs_reg: fv.reg,
                    ty: fv.ty,
                });
            }
        }

        prog.vs = Some(vs);
        prog.fs = Some(fs);
        prog.attrib_locations = attrib_locations;
        prog.attrib_vs_regs = attrib_vs_regs;
        prog.uniforms = uniforms;
        prog.varyings = varyings;
        prog.linked = true;
        prog.info_log.clear();
        true
    }

    pub fn use_program(&mut self, prog_id: Option<u32>) {
        self.current_program = prog_id;
    }

    pub fn get_attrib_location(&self, prog_id: u32, name: &str) -> i32 {
        self.programs
            .get(&prog_id)
            .and_then(|p| p.attrib_locations.get(name).copied())
            .map(|l| l as i32)
            .unwrap_or(-1)
    }

    pub fn get_uniform_location(&self, prog_id: u32, name: &str) -> Option<u32> {
        let clean = name.strip_suffix("[0]").unwrap_or(name);
        self.programs
            .get(&prog_id)?
            .uniforms
            .iter()
            .position(|u| u.name == clean)
            .map(|idx| idx as u32)
    }

    pub fn set_uniform(&mut self, loc: u32, val: GlslVal) {
        let Some(pid) = self.current_program else {
            return;
        };
        if let Some(prog) = self.programs.get_mut(&pid) {
            if let Some(slot) = prog.uniforms.get_mut(loc as usize) {
                slot.value = val;
            }
        }
    }

    // --- Textures & FBOs ---

    pub fn create_texture(&mut self) -> u32 {
        let id = self.alloc_id();
        self.textures.insert(id, GlTextureObj::default());
        id
    }

    pub fn active_texture(&mut self, texture_enum: u32) {
        if texture_enum >= TEXTURE0 && texture_enum < TEXTURE0 + 32 {
            self.active_tex_unit = (texture_enum - TEXTURE0) as usize;
        }
    }

    pub fn bind_texture(&mut self, _target: u32, tex_id: Option<u32>) {
        self.tex_units_2d[self.active_tex_unit] = tex_id;
    }

    pub fn tex_parameteri(&mut self, _target: u32, pname: u32, param: u32) {
        let Some(tid) = self.tex_units_2d[self.active_tex_unit] else {
            return;
        };
        let Some(tex) = self.textures.get_mut(&tid) else {
            return;
        };
        match pname {
            TEXTURE_WRAP_S => tex.wrap_s = param,
            TEXTURE_WRAP_T => tex.wrap_t = param,
            TEXTURE_MIN_FILTER => tex.min_filter = param,
            TEXTURE_MAG_FILTER => tex.mag_filter = param,
            _ => {}
        }
    }

    pub fn tex_image_2d(
        &mut self,
        width: u32,
        height: u32,
        format: u32,
        pixels: Option<&[u8]>,
    ) {
        let Some(tid) = self.tex_units_2d[self.active_tex_unit] else {
            return;
        };
        let w = width.clamp(1, 4096);
        let h = height.clamp(1, 4096);
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];

        if let Some(src) = pixels {
            let bpp = match format {
                ALPHA | LUMINANCE => 1,
                LUMINANCE_ALPHA => 2,
                RGB | RGB8 => 3,
                _ => 4,
            };
            if src.len() >= (w as usize) * (h as usize) * bpp {
                for y in 0..(h as usize) {
                    let src_y = if self.unpack_flip_y {
                        (h as usize) - 1 - y
                    } else {
                        y
                    };
                    for x in 0..(w as usize) {
                        let si = (src_y * (w as usize) + x) * bpp;
                        let di = (y * (w as usize) + x) * 4;
                        let mut pix = match bpp {
                            1 => {
                                if format == ALPHA {
                                    [0, 0, 0, src[si]]
                                } else {
                                    [src[si], src[si], src[si], 255]
                                }
                            }
                            2 => [src[si], src[si], src[si], src[si + 1]],
                            3 => [src[si], src[si + 1], src[si + 2], 255],
                            _ => [src[si], src[si + 1], src[si + 2], src[si + 3]],
                        };
                        if self.unpack_premultiply_alpha && pix[3] < 255 {
                            let a = pix[3] as u32;
                            pix[0] = ((pix[0] as u32 * a + 127) / 255) as u8;
                            pix[1] = ((pix[1] as u32 * a + 127) / 255) as u8;
                            pix[2] = ((pix[2] as u32 * a + 127) / 255) as u8;
                        }
                        rgba[di..di + 4].copy_from_slice(&pix);
                    }
                }
            }
        }

        if let Some(tex) = self.textures.get_mut(&tid) {
            tex.width = w;
            tex.height = h;
            tex.rgba = rgba;
        }
    }

    pub fn create_framebuffer(&mut self) -> u32 {
        let id = self.alloc_id();
        self.framebuffers.insert(id, GlFramebufferObj::default());
        id
    }

    pub fn bind_framebuffer(&mut self, id: Option<u32>) {
        self.bound_framebuffer = id.filter(|&x| x != 0);
    }

    pub fn framebuffer_texture_2d(&mut self, attachment: u32, tex_id: Option<u32>) {
        if attachment == COLOR_ATTACHMENT0 {
            if let Some(fid) = self.bound_framebuffer {
                if let Some(fbo) = self.framebuffers.get_mut(&fid) {
                    fbo.color_tex = tex_id;
                }
            }
        }
    }

    pub fn create_renderbuffer(&mut self) -> u32 {
        let id = self.alloc_id();
        self.renderbuffers.insert(
            id,
            GlRenderbufferObj {
                width: 1,
                height: 1,
                depth: vec![1.0],
            },
        );
        id
    }

    pub fn bind_renderbuffer(&mut self, id: Option<u32>) {
        self.bound_renderbuffer = id.filter(|&x| x != 0);
    }

    pub fn renderbuffer_storage(&mut self, width: u32, height: u32) {
        let w = width.clamp(1, 4096);
        let h = height.clamp(1, 4096);
        if let Some(rbid) = self.bound_renderbuffer {
            if let Some(rb) = self.renderbuffers.get_mut(&rbid) {
                rb.width = w;
                rb.height = h;
                rb.depth = vec![1.0; (w as usize) * (h as usize)];
            }
        }
    }

    pub fn framebuffer_renderbuffer(&mut self, attachment: u32, rb_id: Option<u32>) {
        if matches!(attachment, DEPTH_ATTACHMENT | DEPTH_STENCIL_ATTACHMENT) {
            if let Some(fid) = self.bound_framebuffer {
                if let Some(fbo) = self.framebuffers.get_mut(&fid) {
                    fbo.depth_rb = rb_id;
                }
            }
        }
    }

    pub fn read_pixels(&self, x: i32, y: i32, w: u32, h: u32) -> Vec<u8> {
        if w as u64 * h as u64 > 4096 * 4096 || w == 0 || h == 0 {
            return Vec::new();
        }
        let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
        for ry in 0..(h as i32) {
            // WebGL `readPixels` uses bottom-left origin
            let gl_y = y.saturating_add(ry);
            let top_y = (self.height as i32 - 1).saturating_sub(gl_y);
            if top_y < 0 || top_y >= self.height as i32 {
                continue;
            }
            for rx in 0..(w as i32) {
                let px = x.saturating_add(rx);
                if px < 0 || px >= self.width as i32 {
                    continue;
                }
                let si = ((top_y as usize) * (self.width as usize) + (px as usize)) * 4;
                let di = ((ry as usize) * (w as usize) + (rx as usize)) * 4;
                out[di..di + 4].copy_from_slice(&self.color_buffer[si..si + 4]);
            }
        }
        out
    }

    // --- 3D Programmable Draw Pipeline ---

    pub fn draw_arrays(&mut self, mode: u32, first: usize, count: usize) {
        self.draw_arrays_instanced(mode, first, count, 1);
    }

    pub fn draw_arrays_instanced(
        &mut self,
        mode: u32,
        first: usize,
        count: usize,
        instance_count: usize,
    ) {
        if count == 0 || instance_count == 0 || count.saturating_mul(instance_count) > 2_000_000 {
            self.last_error = INVALID_VALUE;
            return;
        }
        let indices: Vec<u32> = (first as u32..(first + count) as u32).collect();
        self.execute_draw(mode, &indices, instance_count);
    }

    pub fn draw_elements(&mut self, mode: u32, count: usize, index_type: u32, byte_offset: usize) {
        self.draw_elements_instanced(mode, count, index_type, byte_offset, 1);
    }

    pub fn draw_elements_instanced(
        &mut self,
        mode: u32,
        count: usize,
        index_type: u32,
        byte_offset: usize,
        instance_count: usize,
    ) {
        if count == 0 || instance_count == 0 || count.saturating_mul(instance_count) > 2_000_000 {
            self.last_error = INVALID_VALUE;
            return;
        }
        let Some(ebo_id) = self
            .vaos
            .get(&self.bound_vao)
            .and_then(|v| v.element_array_buffer)
        else {
            self.last_error = INVALID_OPERATION;
            return;
        };
        let Some(ebo) = self.buffers.get(&ebo_id) else {
            return;
        };
        let mut indices = Vec::with_capacity(count);
        for i in 0..count {
            let idx_val = match index_type {
                UNSIGNED_BYTE => {
                    let off = byte_offset + i;
                    if off >= ebo.data.len() {
                        break;
                    }
                    ebo.data[off] as u32
                }
                UNSIGNED_SHORT => {
                    let off = byte_offset + i * 2;
                    if off + 2 > ebo.data.len() {
                        break;
                    }
                    u16::from_le_bytes([ebo.data[off], ebo.data[off + 1]]) as u32
                }
                UNSIGNED_INT => {
                    let off = byte_offset + i * 4;
                    if off + 4 > ebo.data.len() {
                        break;
                    }
                    u32::from_le_bytes([
                        ebo.data[off],
                        ebo.data[off + 1],
                        ebo.data[off + 2],
                        ebo.data[off + 3],
                    ])
                }
                _ => return,
            };
            indices.push(idx_val);
        }
        self.execute_draw(mode, &indices, instance_count);
    }

    fn execute_draw(&mut self, mode: u32, indices: &[u32], instance_count: usize) {
        let Some(pid) = self.current_program else {
            return;
        };
        let Some(prog) = self.programs.get(&pid).cloned() else {
            return;
        };
        if !prog.linked {
            return;
        }
        let (Some(vs), Some(fs)) = (&prog.vs, &prog.fs) else {
            return;
        };
        let Some(vao) = self.vaos.get(&self.bound_vao).cloned() else {
            return;
        };

        let mut base_vs_regs = [GlslVal::Float(0.0); MAX_SHADER_REGS];
        let mut base_fs_regs = [GlslVal::Float(0.0); MAX_SHADER_REGS];
        base_vs_regs[REG_GL_POSITION as usize] = GlslVal::Vec4([0.0, 0.0, 0.0, 1.0]);
        base_vs_regs[REG_GL_POINTSIZE as usize] = GlslVal::Float(1.0);
        base_fs_regs[fs.frag_out_reg as usize] = GlslVal::Vec4([0.0, 0.0, 0.0, 1.0]);

        for u in &prog.uniforms {
            if let Some(vr) = u.vs_reg {
                base_vs_regs[vr as usize] = u.value;
            }
            if let Some(fr) = u.fs_reg {
                base_fs_regs[fr as usize] = u.value;
            }
        }

        let n_varyings = prog.varyings.len();
        let mut shaded_verts: Vec<ShadedVertex> = Vec::with_capacity(indices.len());

        for inst_idx in 0..instance_count {
            shaded_verts.clear();
            {
                let tex_sampler = ContextTextureView {
                    textures: &self.textures,
                    units: &self.tex_units_2d,
                };
                for &v_idx in indices {
                    let mut vs_regs = base_vs_regs;
                    for &(loc, vs_reg, att_ty) in &prog.attrib_vs_regs {
                        let raw4 =
                            self.fetch_vertex_attrib(&vao, loc as usize, v_idx as usize, inst_idx);
                        vs_regs[vs_reg as usize] = GlslVal::from_vec4_typed(raw4, att_ty);
                    }

                    let _ = execute_shader(vs, &mut vs_regs, &tex_sampler);
                    let clip = vs_regs[REG_GL_POSITION as usize].to_vec4();
                    let point_size = vs_regs[REG_GL_POINTSIZE as usize]
                        .as_f32()
                        .clamp(1.0, 128.0);
                    let mut vars = Vec::with_capacity(n_varyings);
                    for vl in &prog.varyings {
                        vars.push(vs_regs[vl.vs_reg as usize].to_vec4());
                    }
                    shaded_verts.push(ShadedVertex {
                        clip,
                        point_size,
                        varyings: vars,
                    });
                }
            }

            // Assemble & rasterize primitives
            let mut prim_list: Vec<[ShadedVertex; 3]> = Vec::new();
            match mode {
                TRIANGLES => {
                    for tri in shaded_verts.chunks_exact(3) {
                        prim_list.push([tri[0].clone(), tri[1].clone(), tri[2].clone()]);
                    }
                }
                TRIANGLE_STRIP => {
                    for i in 2..shaded_verts.len() {
                        if (i & 1) == 0 {
                            prim_list.push([
                                shaded_verts[i - 2].clone(),
                                shaded_verts[i - 1].clone(),
                                shaded_verts[i].clone(),
                            ]);
                        } else {
                            prim_list.push([
                                shaded_verts[i - 1].clone(),
                                shaded_verts[i - 2].clone(),
                                shaded_verts[i].clone(),
                            ]);
                        }
                    }
                }
                TRIANGLE_FAN => {
                    for i in 2..shaded_verts.len() {
                        prim_list.push([
                            shaded_verts[0].clone(),
                            shaded_verts[i - 1].clone(),
                            shaded_verts[i].clone(),
                        ]);
                    }
                }
                LINES => {
                    for seg in shaded_verts.chunks_exact(2) {
                        self.rasterize_line(&seg[0], &seg[1], fs, &prog.varyings, &base_fs_regs);
                    }
                    continue;
                }
                LINE_STRIP => {
                    for i in 1..shaded_verts.len() {
                        self.rasterize_line(
                            &shaded_verts[i - 1],
                            &shaded_verts[i],
                            fs,
                            &prog.varyings,
                            &base_fs_regs,
                        );
                    }
                    continue;
                }
                LINE_LOOP => {
                    if shaded_verts.len() >= 2 {
                        for i in 0..shaded_verts.len() {
                            self.rasterize_line(
                                &shaded_verts[i],
                                &shaded_verts[(i + 1) % shaded_verts.len()],
                                fs,
                                &prog.varyings,
                                &base_fs_regs,
                            );
                        }
                    }
                    continue;
                }
                POINTS => {
                    for pt in &shaded_verts {
                        self.rasterize_point(pt, fs, &prog.varyings, &base_fs_regs);
                    }
                    continue;
                }
                _ => continue,
            }

            for tri in prim_list {
                for clipped in clip_triangle_near_w(&tri) {
                    self.rasterize_triangle(&clipped, fs, &prog.varyings, &base_fs_regs);
                }
            }
        }
    }

    fn fetch_vertex_attrib(
        &self,
        vao: &VertexArrayObject,
        loc: usize,
        vertex_idx: usize,
        instance_idx: usize,
    ) -> [f32; 4] {
        let binding = &vao.attribs[loc];
        if !binding.enabled {
            return self.generic_attribs[loc];
        }
        let Some(bid) = binding.buffer else {
            return self.generic_attribs[loc];
        };
        let Some(buf) = self.buffers.get(&bid) else {
            return self.generic_attribs[loc];
        };

        let elem_idx = if binding.divisor == 0 {
            vertex_idx
        } else {
            instance_idx / (binding.divisor as usize)
        };

        let comp_bytes = match binding.comp_type {
            BYTE | UNSIGNED_BYTE => 1,
            SHORT | UNSIGNED_SHORT => 2,
            _ => 4,
        };
        let stride = if binding.stride > 0 {
            binding.stride
        } else {
            (binding.size as usize) * comp_bytes
        };
        let base = binding.offset + elem_idx * stride;

        let mut out = [0.0, 0.0, 0.0, 1.0];
        for c in 0..(binding.size as usize) {
            let off = base + c * comp_bytes;
            if off + comp_bytes > buf.data.len() {
                break;
            }
            let s = &buf.data[off..off + comp_bytes];
            out[c] = match binding.comp_type {
                FLOAT => f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                BYTE => {
                    let v = (s[0] as i8) as f32;
                    if binding.normalized {
                        (v / 127.0).max(-1.0)
                    } else {
                        v
                    }
                }
                UNSIGNED_BYTE => {
                    let v = s[0] as f32;
                    if binding.normalized { v / 255.0 } else { v }
                }
                SHORT => {
                    let v = i16::from_le_bytes([s[0], s[1]]) as f32;
                    if binding.normalized {
                        (v / 32767.0).max(-1.0)
                    } else {
                        v
                    }
                }
                UNSIGNED_SHORT => {
                    let v = u16::from_le_bytes([s[0], s[1]]) as f32;
                    if binding.normalized { v / 65535.0 } else { v }
                }
                INT => i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32,
                UNSIGNED_INT => u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32,
                _ => 0.0,
            };
        }
        out
    }

    fn current_target_size(&self) -> (u32, u32) {
        if let Some(fid) = self.bound_framebuffer {
            if let Some(fbo) = self.framebuffers.get(&fid) {
                if let Some(tid) = fbo.color_tex {
                    if let Some(tex) = self.textures.get(&tid) {
                        return (tex.width, tex.height);
                    }
                }
            }
        }
        (self.width, self.height)
    }

    fn effective_clip_bounds(&self, target_w: u32, target_h: u32) -> (i32, i32, i32, i32) {
        if !self.scissor_test {
            return (0, 0, target_w as i32, target_h as i32);
        }
        // WebGL scissor origin `(sx, sy)` is bottom-left! Convert to top-down `(y0..y1)`.
        let sx = self.scissor[0];
        let sy = self.scissor[1];
        let sw = self.scissor[2];
        let sh = self.scissor[3];
        let x0 = sx.clamp(0, target_w as i32);
        let x1 = (sx + sw).clamp(0, target_w as i32);
        let y0 = ((target_h as i32) - (sy + sh)).clamp(0, target_h as i32);
        let y1 = ((target_h as i32) - sy).clamp(0, target_h as i32);
        (x0, y0, x1, y1)
    }

    #[inline]
    fn clip_to_screen(&self, clip: [f32; 4], target_h: u32) -> (f32, f32, f32, f32) {
        let inv_w = 1.0 / clip[3];
        let ndc_x = clip[0] * inv_w;
        let ndc_y = clip[1] * inv_w;
        let ndc_z = clip[2] * inv_w;

        let vx = self.viewport[0] as f32;
        let vy = self.viewport[1] as f32;
        let vw = self.viewport[2] as f32;
        let vh = self.viewport[3] as f32;

        let sx = vx + (ndc_x * 0.5 + 0.5) * vw;
        // Convert GL bottom-up Y to top-down framebuffer Y!
        let gl_y = vy + (ndc_y * 0.5 + 0.5) * vh;
        let sy = (target_h as f32) - gl_y;
        let depth = (ndc_z * 0.5 + 0.5).clamp(0.0, 1.0);
        (sx, sy, depth, inv_w)
    }

    fn rasterize_triangle(
        &mut self,
        tri: &[ShadedVertex; 3],
        fs: &CompiledShader,
        varyings: &[VaryingLink],
        base_fs_regs: &[GlslVal; MAX_SHADER_REGS],
    ) {
        let (target_w, target_h) = self.current_target_size();
        let (cx0, cy0, cx1, cy1) = self.effective_clip_bounds(target_w, target_h);

        let (x0, y0, z0, iw0) = self.clip_to_screen(tri[0].clip, target_h);
        let (x1, y1, z1, iw1) = self.clip_to_screen(tri[1].clip, target_h);
        let (x2, y2, z2, iw2) = self.clip_to_screen(tri[2].clip, target_h);

        if !(x0.is_finite()
            && y0.is_finite()
            && x1.is_finite()
            && y1.is_finite()
            && x2.is_finite()
            && y2.is_finite())
        {
            return;
        }

        // Signed area in top-down screen coordinates (`+Y` down flips CCW sign vs bottom-up)
        let area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
        if !area.is_finite() || area.abs() < 1e-5 {
            return;
        }
        // In top-down screen space (`sy = H - gl_y`), GL CCW corresponds to `area < 0`!
        let is_ccw = area < 0.0;
        let front_facing = if self.front_face == CCW {
            is_ccw
        } else {
            !is_ccw
        };

        if self.cull_face {
            match self.cull_mode {
                FRONT_AND_BACK => return,
                BACK if !front_facing => return,
                FRONT if front_facing => return,
                _ => {}
            }
        }

        let min_x = (x0.min(x1).min(x2).floor() as i32).max(cx0);
        let max_x = (x0.max(x1).max(x2).ceil() as i32).min(cx1);
        let min_y = (y0.min(y1).min(y2).floor() as i32).max(cy0);
        let max_y = (y0.max(y1).max(y2).ceil() as i32).min(cy1);
        if min_x >= max_x || min_y >= max_y {
            return;
        }

        let inv_area = 1.0 / area;
        let n_var = varyings.len();

        for py in min_y..max_y {
            let fy = py as f32 + 0.5;
            for px in min_x..max_x {
                let fx = px as f32 + 0.5;

                let w0 = ((x1 - fx) * (y2 - fy) - (y1 - fy) * (x2 - fx)) * inv_area;
                let w1 = ((x2 - fx) * (y0 - fy) - (y2 - fy) * (x0 - fx)) * inv_area;
                let w2 = 1.0 - w0 - w1;

                if w0 < -1e-5 || w1 < -1e-5 || w2 < -1e-5 {
                    continue;
                }

                let depth = (w0 * z0 + w1 * z1 + w2 * z2).clamp(0.0, 1.0);
                if self.depth_test && !fs.uses_discard && !self.test_depth(px as u32, py as u32, depth)
                {
                    continue;
                }

                let interp_iw = w0 * iw0 + w1 * iw1 + w2 * iw2;
                if interp_iw.abs() < 1e-10 {
                    continue;
                }
                let persp_w = 1.0 / interp_iw;

                let mut fs_regs = *base_fs_regs;
                fs_regs[REG_GL_FRAGCOORD as usize] = GlslVal::Vec4([
                    fx,
                    (target_h as f32) - fy,
                    depth,
                    interp_iw,
                ]);
                fs_regs[REG_GL_FRONTFACING as usize] = GlslVal::Bool(front_facing);

                let b0 = w0 * iw0 * persp_w;
                let b1 = w1 * iw1 * persp_w;
                let b2 = w2 * iw2 * persp_w;

                for vi in 0..n_var {
                    let v0 = tri[0].varyings[vi];
                    let v1 = tri[1].varyings[vi];
                    let v2 = tri[2].varyings[vi];
                    let interp = [
                        b0 * v0[0] + b1 * v1[0] + b2 * v2[0],
                        b0 * v0[1] + b1 * v1[1] + b2 * v2[1],
                        b0 * v0[2] + b1 * v1[2] + b2 * v2[2],
                        b0 * v0[3] + b1 * v1[3] + b2 * v2[3],
                    ];
                    fs_regs[varyings[vi].fs_reg as usize] =
                        GlslVal::from_vec4_typed(interp, varyings[vi].ty);
                }

                let kept = {
                    let sampler = ContextTextureView {
                        textures: &self.textures,
                        units: &self.tex_units_2d,
                    };
                    execute_shader(fs, &mut fs_regs, &sampler)
                };
                if !kept {
                    continue;
                }

                if self.depth_test {
                    if fs.uses_discard && !self.test_depth(px as u32, py as u32, depth) {
                        continue;
                    }
                    if self.depth_mask {
                        self.write_depth(px as u32, py as u32, depth);
                    }
                }

                let out_col = fs_regs[fs.frag_out_reg as usize].to_vec4();
                self.write_color(px as u32, py as u32, out_col);
            }
        }
    }

    fn rasterize_line(
        &mut self,
        v0: &ShadedVertex,
        v1: &ShadedVertex,
        fs: &CompiledShader,
        varyings: &[VaryingLink],
        base_fs_regs: &[GlslVal; MAX_SHADER_REGS],
    ) {
        if v0.clip[3] <= 1e-4 || v1.clip[3] <= 1e-4 {
            return;
        }
        let (target_w, target_h) = self.current_target_size();
        let (cx0, cy0, cx1, cy1) = self.effective_clip_bounds(target_w, target_h);
        let (x0, y0, z0, iw0) = self.clip_to_screen(v0.clip, target_h);
        let (x1, y1, z1, iw1) = self.clip_to_screen(v1.clip, target_h);

        let steps = ((x1 - x0).abs().max((y1 - y0).abs()).ceil() as usize).clamp(1, 4096);
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let px = (x0 + (x1 - x0) * t).floor() as i32;
            let py = (y0 + (y1 - y0) * t).floor() as i32;
            if px < cx0 || px >= cx1 || py < cy0 || py >= cy1 {
                continue;
            }
            let depth = (z0 + (z1 - z0) * t).clamp(0.0, 1.0);
            if self.depth_test && !self.test_depth(px as u32, py as u32, depth) {
                continue;
            }
            let mut fs_regs = *base_fs_regs;
            fs_regs[REG_GL_FRAGCOORD as usize] = GlslVal::Vec4([
                px as f32 + 0.5,
                (target_h as f32) - (py as f32 + 0.5),
                depth,
                iw0 * (1.0 - t) + iw1 * t,
            ]);
            for (vi, vl) in varyings.iter().enumerate() {
                let a = v0.varyings[vi];
                let b = v1.varyings[vi];
                let m = [
                    a[0] + (b[0] - a[0]) * t,
                    a[1] + (b[1] - a[1]) * t,
                    a[2] + (b[2] - a[2]) * t,
                    a[3] + (b[3] - a[3]) * t,
                ];
                fs_regs[vl.fs_reg as usize] = GlslVal::from_vec4_typed(m, vl.ty);
            }
            let kept = {
                let sampler = ContextTextureView {
                    textures: &self.textures,
                    units: &self.tex_units_2d,
                };
                execute_shader(fs, &mut fs_regs, &sampler)
            };
            if kept {
                if self.depth_test && self.depth_mask {
                    self.write_depth(px as u32, py as u32, depth);
                }
                self.write_color(px as u32, py as u32, fs_regs[fs.frag_out_reg as usize].to_vec4());
            }
        }
    }

    fn rasterize_point(
        &mut self,
        v: &ShadedVertex,
        fs: &CompiledShader,
        varyings: &[VaryingLink],
        base_fs_regs: &[GlslVal; MAX_SHADER_REGS],
    ) {
        if v.clip[3] <= 1e-4 {
            return;
        }
        let (target_w, target_h) = self.current_target_size();
        let (cx0, cy0, cx1, cy1) = self.effective_clip_bounds(target_w, target_h);
        let (sx, sy, depth, iw) = self.clip_to_screen(v.clip, target_h);
        let half = v.point_size * 0.5;
        let x0 = ((sx - half).floor() as i32).max(cx0);
        let x1 = ((sx + half).ceil() as i32).min(cx1);
        let y0 = ((sy - half).floor() as i32).max(cy0);
        let y1 = ((sy + half).ceil() as i32).min(cy1);

        for py in y0..y1 {
            for px in x0..x1 {
                if self.depth_test && !self.test_depth(px as u32, py as u32, depth) {
                    continue;
                }
                let mut fs_regs = *base_fs_regs;
                fs_regs[REG_GL_FRAGCOORD as usize] = GlslVal::Vec4([
                    px as f32 + 0.5,
                    (target_h as f32) - (py as f32 + 0.5),
                    depth,
                    iw,
                ]);
                for (vi, vl) in varyings.iter().enumerate() {
                    fs_regs[vl.fs_reg as usize] = GlslVal::from_vec4_typed(v.varyings[vi], vl.ty);
                }
                let kept = {
                    let sampler = ContextTextureView {
                        textures: &self.textures,
                        units: &self.tex_units_2d,
                    };
                    execute_shader(fs, &mut fs_regs, &sampler)
                };
                if kept {
                    if self.depth_test && self.depth_mask {
                        self.write_depth(px as u32, py as u32, depth);
                    }
                    self.write_color(
                        px as u32,
                        py as u32,
                        fs_regs[fs.frag_out_reg as usize].to_vec4(),
                    );
                }
            }
        }
    }

    fn test_depth(&self, x: u32, y: u32, z: f32) -> bool {
        let cur = if let Some(fid) = self.bound_framebuffer {
            self.framebuffers
                .get(&fid)
                .and_then(|f| f.depth_rb)
                .and_then(|rbid| self.renderbuffers.get(&rbid))
                .and_then(|rb| rb.depth.get((y * rb.width + x) as usize).copied())
                .unwrap_or(1.0)
        } else {
            self.depth_buffer[(y * self.width + x) as usize]
        };

        match self.depth_func {
            NEVER => false,
            LESS => z < cur,
            EQUAL => (z - cur).abs() < 1e-6,
            LEQUAL => z <= cur,
            GREATER => z > cur,
            NOTEQUAL => (z - cur).abs() >= 1e-6,
            GEQUAL => z >= cur,
            ALWAYS => true,
            _ => z < cur,
        }
    }

    fn write_depth(&mut self, x: u32, y: u32, z: f32) {
        if let Some(fid) = self.bound_framebuffer {
            if let Some(rbid) = self.framebuffers.get(&fid).and_then(|f| f.depth_rb) {
                if let Some(rb) = self.renderbuffers.get_mut(&rbid) {
                    let idx = (y * rb.width + x) as usize;
                    if idx < rb.depth.len() {
                        rb.depth[idx] = z;
                    }
                }
            }
        } else {
            self.depth_buffer[(y * self.width + x) as usize] = z;
        }
    }

    fn write_color(&mut self, x: u32, y: u32, src_raw: [f32; 4]) {
        let src = [
            src_raw[0].clamp(0.0, 1.0),
            src_raw[1].clamp(0.0, 1.0),
            src_raw[2].clamp(0.0, 1.0),
            src_raw[3].clamp(0.0, 1.0),
        ];

        let blend = self.blend;
        let s_rgb = self.blend_src_rgb;
        let d_rgb = self.blend_dst_rgb;
        let s_a = self.blend_src_a;
        let d_a = self.blend_dst_a;
        let eq = self.blend_eq;
        let mask = self.color_mask;

        let apply_to_pixel = |dst_bytes: &mut [u8]| {
            let final_rgba = if !blend {
                [
                    (src[0] * 255.0).round() as u8,
                    (src[1] * 255.0).round() as u8,
                    (src[2] * 255.0).round() as u8,
                    (src[3] * 255.0).round() as u8,
                ]
            } else {
                let dst = [
                    dst_bytes[0] as f32 / 255.0,
                    dst_bytes[1] as f32 / 255.0,
                    dst_bytes[2] as f32 / 255.0,
                    dst_bytes[3] as f32 / 255.0,
                ];
                let sf = eval_blend_factor(s_rgb, src, dst);
                let df = eval_blend_factor(d_rgb, src, dst);
                let sfa = eval_blend_factor(s_a, src, dst)[3];
                let dfa = eval_blend_factor(d_a, src, dst)[3];

                let mut out = [0.0f32; 4];
                for c in 0..3 {
                    out[c] = match eq {
                        FUNC_SUBTRACT => src[c] * sf[c] - dst[c] * df[c],
                        FUNC_REVERSE_SUBTRACT => dst[c] * df[c] - src[c] * sf[c],
                        _ => src[c] * sf[c] + dst[c] * df[c],
                    };
                }
                out[3] = src[3] * sfa + dst[3] * dfa;
                [
                    (out[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (out[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (out[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (out[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                ]
            };

            for c in 0..4 {
                if mask[c] {
                    dst_bytes[c] = final_rgba[c];
                }
            }
        };

        if let Some(fid) = self.bound_framebuffer {
            if let Some(tid) = self.framebuffers.get(&fid).and_then(|f| f.color_tex) {
                if let Some(tex) = self.textures.get_mut(&tid) {
                    let idx = ((y * tex.width + x) as usize) * 4;
                    if idx + 4 <= tex.rgba.len() {
                        apply_to_pixel(&mut tex.rgba[idx..idx + 4]);
                    }
                }
            }
        } else {
            let idx = ((y * self.width + x) as usize) * 4;
            apply_to_pixel(&mut self.color_buffer[idx..idx + 4]);
        }
    }
}

#[derive(Clone)]
struct ShadedVertex {
    clip: [f32; 4],
    point_size: f32,
    varyings: Vec<[f32; 4]>,
}

/// Clips a triangle against the near homogeneous plane `clip.w >= 1e-4` (Sutherland-Hodgman).
fn clip_triangle_near_w(tri: &[ShadedVertex; 3]) -> Vec<[ShadedVertex; 3]> {
    const W_EPS: f32 = 1e-4;
    let in0 = tri[0].clip[3] >= W_EPS;
    let in1 = tri[1].clip[3] >= W_EPS;
    let in2 = tri[2].clip[3] >= W_EPS;

    if in0 && in1 && in2 {
        return vec![tri.clone()];
    }
    if !in0 && !in1 && !in2 {
        return Vec::new();
    }

    let mut poly: Vec<ShadedVertex> = Vec::with_capacity(4);
    for i in 0..3 {
        let a = &tri[i];
        let b = &tri[(i + 1) % 3];
        let a_in = a.clip[3] >= W_EPS;
        let b_in = b.clip[3] >= W_EPS;

        if a_in {
            poly.push(a.clone());
        }
        if a_in != b_in {
            let t = ((W_EPS - a.clip[3]) / (b.clip[3] - a.clip[3])).clamp(0.0, 1.0);
            let mut vars = Vec::with_capacity(a.varyings.len());
            for k in 0..a.varyings.len() {
                let va = a.varyings[k];
                let vb = b.varyings[k];
                vars.push([
                    va[0] + (vb[0] - va[0]) * t,
                    va[1] + (vb[1] - va[1]) * t,
                    va[2] + (vb[2] - va[2]) * t,
                    va[3] + (vb[3] - va[3]) * t,
                ]);
            }
            poly.push(ShadedVertex {
                clip: [
                    a.clip[0] + (b.clip[0] - a.clip[0]) * t,
                    a.clip[1] + (b.clip[1] - a.clip[1]) * t,
                    a.clip[2] + (b.clip[2] - a.clip[2]) * t,
                    W_EPS,
                ],
                point_size: a.point_size + (b.point_size - a.point_size) * t,
                varyings: vars,
            });
        }
    }

    let mut out = Vec::new();
    for i in 2..poly.len() {
        out.push([poly[0].clone(), poly[i - 1].clone(), poly[i].clone()]);
    }
    out
}

struct ContextTextureView<'a> {
    textures: &'a HashMap<u32, GlTextureObj>,
    units: &'a [Option<u32>; 32],
}

impl TextureSampler for ContextTextureView<'_> {
    fn sample_2d(&self, unit: i32, u: f32, v: f32) -> [f32; 4] {
        let u_idx = (unit.max(0) as usize).min(31);
        let Some(tid) = self.units[u_idx] else {
            return [1.0, 1.0, 1.0, 1.0];
        };
        let Some(tex) = self.textures.get(&tid) else {
            return [1.0, 1.0, 1.0, 1.0];
        };
        if tex.width == 0 || tex.height == 0 {
            return [0.0, 0.0, 0.0, 1.0];
        }

        let su = wrap_coord(u, tex.wrap_s);
        let sv = wrap_coord(v, tex.wrap_t);

        if tex.mag_filter == NEAREST || (tex.width == 1 && tex.height == 1) {
            let px = ((su * tex.width as f32).floor() as u32).min(tex.width - 1);
            let py = ((sv * tex.height as f32).floor() as u32).min(tex.height - 1);
            let i = ((py * tex.width + px) as usize) * 4;
            return [
                tex.rgba[i] as f32 / 255.0,
                tex.rgba[i + 1] as f32 / 255.0,
                tex.rgba[i + 2] as f32 / 255.0,
                tex.rgba[i + 3] as f32 / 255.0,
            ];
        }

        // Bilinear texture sampling
        let fx = (su * (tex.width as f32) - 0.5).clamp(0.0, (tex.width - 1) as f32);
        let fy = (sv * (tex.height as f32) - 0.5).clamp(0.0, (tex.height - 1) as f32);
        let x0 = fx.floor() as u32;
        let y0 = fy.floor() as u32;
        let x1 = (x0 + 1).min(tex.width - 1);
        let y1 = (y0 + 1).min(tex.height - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let i00 = ((y0 * tex.width + x0) as usize) * 4;
        let i10 = ((y0 * tex.width + x1) as usize) * 4;
        let i01 = ((y1 * tex.width + x0) as usize) * 4;
        let i11 = ((y1 * tex.width + x1) as usize) * 4;

        let mut out = [0.0f32; 4];
        for c in 0..4 {
            let top = tex.rgba[i00 + c] as f32 * (1.0 - tx) + tex.rgba[i10 + c] as f32 * tx;
            let bot = tex.rgba[i01 + c] as f32 * (1.0 - tx) + tex.rgba[i11 + c] as f32 * tx;
            out[c] = (top * (1.0 - ty) + bot * ty) / 255.0;
        }
        out
    }
}

fn wrap_coord(x: f32, mode: u32) -> f32 {
    match mode {
        CLAMP_TO_EDGE => x.clamp(0.0, 1.0),
        MIRRORED_REPEAT => {
            let m = x.rem_euclid(2.0);
            if m > 1.0 { 2.0 - m } else { m }
        }
        _ => x.rem_euclid(1.0),
    }
}

fn eval_blend_factor(factor: u32, src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
    match factor {
        ZERO => [0.0; 4],
        ONE => [1.0; 4],
        SRC_COLOR => src,
        ONE_MINUS_SRC_COLOR => [1.0 - src[0], 1.0 - src[1], 1.0 - src[2], 1.0 - src[3]],
        DST_COLOR => dst,
        ONE_MINUS_DST_COLOR => [1.0 - dst[0], 1.0 - dst[1], 1.0 - dst[2], 1.0 - dst[3]],
        SRC_ALPHA => [src[3]; 4],
        ONE_MINUS_SRC_ALPHA => [1.0 - src[3]; 4],
        DST_ALPHA => [dst[3]; 4],
        ONE_MINUS_DST_ALPHA => [1.0 - dst[3]; 4],
        SRC_ALPHA_SATURATE => {
            let f = src[3].min(1.0 - dst[3]);
            [f, f, f, 1.0]
        }
        _ => [1.0; 4],
    }
}

fn clear_rgba_rect(
    buf: &mut [u8],
    width: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    col: [u8; 4],
    mask: [bool; 4],
) {
    let w = width as usize;
    for py in y0..y1 {
        for px in x0..x1 {
            let idx = ((py as usize) * w + (px as usize)) * 4;
            for c in 0..4 {
                if mask[c] {
                    buf[idx + c] = col[c];
                }
            }
        }
    }
}

fn clear_depth_rect(buf: &mut [f32], width: u32, x0: i32, y0: i32, x1: i32, y1: i32, d: f32) {
    let w = width as usize;
    for py in y0..y1 {
        let start = (py as usize) * w + (x0 as usize);
        let end = (py as usize) * w + (x1 as usize);
        buf[start..end].fill(d);
    }
}
