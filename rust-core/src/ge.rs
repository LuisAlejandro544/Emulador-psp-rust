//! Motor gráfico GE (Graphics Engine) en Rust puro para Display Lists y rasterización en VRAM.
//! - Mantiene la cola de Display Lists (`sceGeListEnQueue`, `UpdateStallAddr`, `ListSync`, `DrawSync`).
//! - Decodifica comandos GE de 32 bits (`VTYPE`, `VADDR`, `IADDR`, `BASE`, `OFFSETADDR`, `JUMP`, `CALL`, `RET`,
//!   `PRIM`, `FBP`/`FBW`/`PSM`, `ZBP`/`ZBW`, `TBP`/`TBW`/`TSIZE`/`TPF`/`TMODE`/`CLOAD`/`CLUT`, `WORLD`/`VIEW`/`PROJ`).
//! - Soporta modo `THROUGH` 2D (`SPRITES` y polígonos de UI/carga) y pipeline 3D con matrices, prueba de profundidad,
//!   prueba/mezcla alfa, texturas lineales o swizzled y paletas CLUT (`T4`/`T8`), escribiendo directo a `MemoryBus`.

use std::collections::HashMap;

use crate::memory::{MemoryBus, PixelFormat, SCREEN_HEIGHT, SCREEN_WIDTH, VRAM_BASE};

/// Estado de ejecución de una Display List GE en cola.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeListStatus {
    Done = 0,
    Queued = 1,
    DrawingDone = 2,
    StallReached = 3,
    CancelDone = 4,
}

#[derive(Debug, Clone)]
pub struct GeDisplayList {
    pub id: i32,
    pub pc: u32,
    pub stall_addr: u32,
    pub status: GeListStatus,
    pub cb_id: i32,
    pub call_stack: Vec<(u32, u32)>,
}

#[derive(Debug, Clone, Default)]
pub struct GeCallbacks {
    pub signal_func: u32,
    pub signal_arg: u32,
    pub finish_func: u32,
    pub finish_arg: u32,
}

#[derive(Debug, Clone, Copy)]
struct DecodedVertex {
    u: f32,
    v: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
    x: f32,
    y: f32,
    z: f32,
    w: f32,
}

impl Default for DecodedVertex {
    fn default() -> Self {
        Self {
            u: 0.0,
            v: 0.0,
            r: 255,
            g: 255,
            b: 255,
            a: 255,
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        }
    }
}

/// Estado completo de registros del procesador gráfico GE (registros 0x00..0xFF).
pub struct GeEngine {
    pub regs: [u32; 256],
    pub base: u32,
    pub offset_addr: u32,
    pub vaddr: u32,
    pub iaddr: u32,

    pub fbp: u32,
    pub fbw: usize,
    pub psm: PixelFormat,
    pub zbp: u32,
    pub zbw: usize,

    pub scissor_x1: i32,
    pub scissor_y1: i32,
    pub scissor_x2: i32,
    pub scissor_y2: i32,

    pub vp_xscale: f32,
    pub vp_yscale: f32,
    pub vp_zscale: f32,
    pub vp_xpos: f32,
    pub vp_ypos: f32,
    pub vp_zpos: f32,
    pub offset_x: f32,
    pub offset_y: f32,

    pub clear_mode: bool,
    pub clear_flags: u8,

    pub depth_test: bool,
    pub depth_func: u8,
    pub depth_write_mask: bool,
    pub alpha_test: bool,
    pub alpha_func: u8,
    pub alpha_ref: u8,
    pub alpha_mask: u8,
    pub alpha_blend: bool,
    pub blend_op: u8,
    pub blend_src: u8,
    pub blend_dst: u8,
    pub blend_sfix: u32,
    pub blend_dfix: u32,

    pub tex_enable: bool,
    pub tex_swizzle: bool,
    pub tex_format: u8,
    pub tex_func: u8,
    pub tex_base: [u32; 8],
    pub tex_stride: [usize; 8],
    pub tex_width: [usize; 8],
    pub tex_height: [usize; 8],

    pub clut_addr: u32,
    pub clut_format: u8,
    pub clut_shift: u8,
    pub clut_mask: u8,
    pub clut_offset: u16,
    pub clut_data: Vec<u32>,

    pub world_mtx: [f32; 16],
    world_idx: usize,
    pub view_mtx: [f32; 16],
    view_idx: usize,
    pub proj_mtx: [f32; 16],
    proj_idx: usize,

    pub lists: HashMap<i32, GeDisplayList>,
    pub list_order: Vec<i32>,
    next_list_id: i32,

    pub callbacks: HashMap<i32, GeCallbacks>,
    next_cb_id: i32,
    pub pending_callbacks: Vec<(u32, u32, i32)>,
}

impl Default for GeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl GeEngine {
    pub fn new() -> Self {
        Self {
            regs: [0; 256],
            base: 0,
            offset_addr: 0,
            vaddr: 0,
            iaddr: 0,
            fbp: VRAM_BASE,
            fbw: 512,
            psm: PixelFormat::Rgba8888,
            zbp: VRAM_BASE + 0x0011_0000,
            zbw: 512,
            scissor_x1: 0,
            scissor_y1: 0,
            scissor_x2: (SCREEN_WIDTH as i32) - 1,
            scissor_y2: (SCREEN_HEIGHT as i32) - 1,
            vp_xscale: 240.0,
            vp_yscale: -136.0,
            vp_zscale: 32767.5,
            vp_xpos: 2048.0,
            vp_ypos: 2048.0,
            vp_zpos: 32767.5,
            offset_x: 2048.0 - 240.0,
            offset_y: 2048.0 - 136.0,
            clear_mode: false,
            clear_flags: 0,
            depth_test: false,
            depth_func: 2,
            depth_write_mask: false,
            alpha_test: false,
            alpha_func: 7,
            alpha_ref: 0,
            alpha_mask: 0xFF,
            alpha_blend: false,
            blend_op: 0,
            blend_src: 2,
            blend_dst: 3,
            blend_sfix: 0,
            blend_dfix: 0,
            tex_enable: false,
            tex_swizzle: false,
            tex_format: 3,
            tex_func: 0,
            tex_base: [0; 8],
            tex_stride: [512; 8],
            tex_width: [256; 8],
            tex_height: [256; 8],
            clut_addr: 0,
            clut_format: 3,
            clut_shift: 0,
            clut_mask: 0xFF,
            clut_offset: 0,
            clut_data: vec![0xFFFF_FFFF; 256],
            world_mtx: identity_4x4(),
            world_idx: 0,
            view_mtx: identity_4x4(),
            view_idx: 0,
            proj_mtx: identity_4x4(),
            proj_idx: 0,
            lists: HashMap::new(),
            list_order: Vec::new(),
            next_list_id: 1,
            callbacks: HashMap::new(),
            next_cb_id: 1,
            pending_callbacks: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn register_callback(&mut self, cb: GeCallbacks) -> i32 {
        let id = self.next_cb_id;
        self.next_cb_id = self.next_cb_id.saturating_add(1);
        self.callbacks.insert(id, cb);
        id
    }

    pub fn unregister_callback(&mut self, cb_id: i32) {
        self.callbacks.remove(&cb_id);
    }

    pub fn enqueue_list(
        &mut self,
        list_addr: u32,
        stall_addr: u32,
        cb_id: i32,
        at_head: bool,
        memory: &mut MemoryBus,
    ) -> i32 {
        let id = self.next_list_id;
        self.next_list_id = self.next_list_id.saturating_add(1);
        self.lists.insert(
            id,
            GeDisplayList {
                id,
                pc: list_addr,
                stall_addr,
                status: GeListStatus::Queued,
                cb_id,
                call_stack: Vec::new(),
            },
        );
        if at_head {
            self.list_order.insert(0, id);
        } else {
            self.list_order.push(id);
        }
        self.process_queued_lists(memory);
        id
    }

    pub fn update_stall_addr(&mut self, list_id: i32, stall_addr: u32, memory: &mut MemoryBus) -> i32 {
        if let Some(list) = self.lists.get_mut(&list_id) {
            list.stall_addr = stall_addr;
            if list.status == GeListStatus::StallReached {
                list.status = GeListStatus::Queued;
            }
        } else {
            return -1;
        }
        self.process_queued_lists(memory);
        0
    }

    pub fn dequeue_list(&mut self, list_id: i32) -> i32 {
        self.list_order.retain(|&id| id != list_id);
        if self.lists.remove(&list_id).is_some() { 0 } else { -1 }
    }

    pub fn list_sync(&mut self, list_id: i32, _sync_type: i32, memory: &mut MemoryBus) -> i32 {
        self.process_queued_lists(memory);
        self.lists
            .get(&list_id)
            .map(|l| l.status as i32)
            .unwrap_or(GeListStatus::Done as i32)
    }

    pub fn draw_sync(&mut self, _sync_type: i32, memory: &mut MemoryBus) -> i32 {
        self.process_queued_lists(memory);
        if self.lists.values().any(|l| {
            matches!(l.status, GeListStatus::Queued | GeListStatus::StallReached)
        }) {
            GeListStatus::StallReached as i32
        } else {
            GeListStatus::Done as i32
        }
    }

    /// Ejecuta todas las Display Lists en cola hasta alcanzar `FINISH`/`END` o `stall_addr`.
    pub fn process_queued_lists(&mut self, memory: &mut MemoryBus) {
        let order = self.list_order.clone();
        for list_id in order {
            let Some(mut list) = self.lists.remove(&list_id) else {
                continue;
            };
            if matches!(list.status, GeListStatus::Done | GeListStatus::CancelDone) {
                self.lists.insert(list_id, list);
                continue;
            }

            let mut steps = 0usize;
            const MAX_STEPS_PER_LIST: usize = 200_000;

            while steps < MAX_STEPS_PER_LIST {
                if list.stall_addr != 0 && (list.pc & 0x1FFF_FFFF) == (list.stall_addr & 0x1FFF_FFFF) {
                    list.status = GeListStatus::StallReached;
                    break;
                }
                let word = memory.read_u32(list.pc);
                list.pc = list.pc.wrapping_add(4);
                steps += 1;

                let cmd = (word >> 24) as u8;
                let arg = word & 0x00FF_FFFF;
                self.regs[cmd as usize] = word;

                match cmd {
                    // NOP
                    0x00 => {}
                    // VADDR
                    0x01 => self.vaddr = self.resolve_addr(arg),
                    // IADDR
                    0x02 => self.iaddr = self.resolve_addr(arg),
                    // PRIM
                    0x04 => {
                        let prim_type = ((arg >> 16) & 0x07) as u8;
                        let count = (arg & 0xFFFF) as usize;
                        self.draw_primitive(prim_type, count, memory);
                    }
                    // JUMP
                    0x08 => {
                        list.pc = self.resolve_addr(arg);
                    }
                    // CALL
                    0x0A => {
                        list.call_stack.push((list.pc, self.offset_addr));
                        list.pc = self.resolve_addr(arg);
                    }
                    // RET
                    0x0B => {
                        if let Some((ret_pc, prev_off)) = list.call_stack.pop() {
                            list.pc = ret_pc;
                            self.offset_addr = prev_off;
                        }
                    }
                    // END
                    0x0C => {
                        list.status = GeListStatus::Done;
                        break;
                    }
                    // SIGNAL
                    0x0E => {
                        if let Some(cb) = self.callbacks.get(&list.cb_id).cloned()
                            && cb.signal_func != 0
                        {
                            self.pending_callbacks.push((cb.signal_func, cb.signal_arg, (arg & 0xFFFF) as i32));
                        }
                    }
                    // FINISH
                    0x0F => {
                        if let Some(cb) = self.callbacks.get(&list.cb_id).cloned()
                            && cb.finish_func != 0
                        {
                            self.pending_callbacks.push((cb.finish_func, cb.finish_arg, (arg & 0xFFFF) as i32));
                        }
                        list.status = GeListStatus::Done;
                    }
                    // BASE
                    0x10 => self.base = (arg & 0x000F_0000) << 8,
                    // VTYPE
                    0x12 => {
                        // Guardado en self.regs[0x12]
                    }
                    // OFFSETADDR
                    0x13 => self.offset_addr = arg << 8,
                    // ORIGIN
                    0x14 => self.offset_addr = list.pc.wrapping_sub(4),

                    // TME / ZTE / ATE / ABE
                    0x1E => self.tex_enable = (arg & 1) != 0,
                    0x20 => self.depth_test = (arg & 1) != 0,
                    0x21 => self.alpha_test = (arg & 1) != 0,
                    0x23 => self.alpha_blend = (arg & 1) != 0,

                    // WORLD / VIEW / PROJ matrices
                    0x3A => self.world_idx = (arg as usize).min(11),
                    0x3B => {
                        if self.world_idx < 12 {
                            let row = self.world_idx / 3;
                            let col = self.world_idx % 3;
                            self.world_mtx[row * 4 + col] = f24_to_f32(arg);
                            self.world_idx += 1;
                        }
                    }
                    0x3C => self.view_idx = (arg as usize).min(11),
                    0x3D => {
                        if self.view_idx < 12 {
                            let row = self.view_idx / 3;
                            let col = self.view_idx % 3;
                            self.view_mtx[row * 4 + col] = f24_to_f32(arg);
                            self.view_idx += 1;
                        }
                    }
                    0x3E => self.proj_idx = (arg as usize).min(15),
                    0x3F => {
                        if self.proj_idx < 16 {
                            self.proj_mtx[self.proj_idx] = f24_to_f32(arg);
                            self.proj_idx += 1;
                        }
                    }

                    // Viewport
                    0x42 => self.vp_xscale = f24_to_f32(arg),
                    0x43 => self.vp_yscale = f24_to_f32(arg),
                    0x44 => self.vp_zscale = f24_to_f32(arg),
                    0x45 => self.vp_xpos = f24_to_f32(arg),
                    0x46 => self.vp_ypos = f24_to_f32(arg),
                    0x47 => self.vp_zpos = f24_to_f32(arg),
                    0x4C => self.offset_x = ((arg & 0xFFFF) as f32) / 16.0,
                    0x4D => self.offset_y = ((arg & 0xFFFF) as f32) / 16.0,

                    // Framebuffer & Zbuffer
                    0x9C => self.fbp = (self.fbp & 0xFF00_0000) | arg,
                    0x9D => {
                        self.fbp = (self.fbp & 0x00FF_FFFF) | ((arg & 0x00FF_0000) << 8);
                        if self.fbp < 0x0400_0000 {
                            self.fbp |= VRAM_BASE;
                        }
                        self.fbw = (arg & 0xFFFF).max(1) as usize;
                    }
                    0x9E => self.zbp = (self.zbp & 0xFF00_0000) | arg,
                    0x9F => {
                        self.zbp = (self.zbp & 0x00FF_FFFF) | ((arg & 0x00FF_0000) << 8);
                        if self.zbp < 0x0400_0000 {
                            self.zbp |= VRAM_BASE;
                        }
                        self.zbw = (arg & 0xFFFF).max(1) as usize;
                    }

                    // Texture bases & strides (TBP0..7, TBW0..7, TSIZE0..7)
                    0xA0..=0xA7 => {
                        let lvl = (cmd - 0xA0) as usize;
                        self.tex_base[lvl] = (self.tex_base[lvl] & 0xFF00_0000) | arg;
                    }
                    0xA8..=0xAF => {
                        let lvl = (cmd - 0xA8) as usize;
                        self.tex_base[lvl] = (self.tex_base[lvl] & 0x00FF_FFFF) | ((arg & 0x00FF_0000) << 8);
                        self.tex_stride[lvl] = (arg & 0xFFFF).max(1) as usize;
                    }
                    0xB8..=0xBF => {
                        let lvl = (cmd - 0xB8) as usize;
                        let w_exp = (arg & 0x0F).min(10);
                        let h_exp = ((arg >> 8) & 0x0F).min(10);
                        self.tex_width[lvl] = 1usize << w_exp;
                        self.tex_height[lvl] = 1usize << h_exp;
                    }

                    // CLUT base & format
                    0xB0 => self.clut_addr = (self.clut_addr & 0xFF00_0000) | arg,
                    0xB1 => self.clut_addr = (self.clut_addr & 0x00FF_FFFF) | ((arg & 0x00FF_0000) << 8),
                    0xC2 => self.tex_swizzle = (arg & 1) != 0,
                    0xC3 => self.tex_format = (arg & 0x0F) as u8,
                    0xC4 => self.load_clut((arg & 0x3F) as usize, memory),
                    0xC5 => {
                        self.clut_format = (arg & 0x03) as u8;
                        self.clut_shift = ((arg >> 2) & 0x1F) as u8;
                        self.clut_mask = ((arg >> 8) & 0xFF) as u8;
                        self.clut_offset = ((arg >> 16) & 0x1F) as u16 * 16;
                    }
                    0xC9 => self.tex_func = (arg & 0x07) as u8,

                    // Pixel format / Clear / Scissor / Depth / Blend
                    0xD2 => self.psm = PixelFormat::from_u32(arg & 0x03),
                    0xD3 => {
                        self.clear_mode = (arg & 1) != 0;
                        self.clear_flags = ((arg >> 8) & 0x07) as u8;
                    }
                    0xD4 => {
                        self.scissor_x1 = (arg & 0x3FF) as i32;
                        self.scissor_y1 = ((arg >> 10) & 0x3FF) as i32;
                    }
                    0xD5 => {
                        self.scissor_x2 = (arg & 0x3FF) as i32;
                        self.scissor_y2 = ((arg >> 10) & 0x3FF) as i32;
                    }
                    0xDB => {
                        self.alpha_func = (arg & 0x07) as u8;
                        self.alpha_ref = ((arg >> 8) & 0xFF) as u8;
                        self.alpha_mask = ((arg >> 16) & 0xFF) as u8;
                    }
                    0xDE => self.depth_func = (arg & 0x07) as u8,
                    0xDF => {
                        self.blend_src = (arg & 0x0F) as u8;
                        self.blend_dst = ((arg >> 4) & 0x0F) as u8;
                        self.blend_op = ((arg >> 8) & 0x07) as u8;
                    }
                    0xE0 => self.blend_sfix = arg,
                    0xE1 => self.blend_dfix = arg,
                    0xE7 => self.depth_write_mask = (arg & 1) != 0,
                    _ => {}
                }
            }

            if steps >= MAX_STEPS_PER_LIST && list.status == GeListStatus::Queued {
                list.status = GeListStatus::Done;
            }
            self.lists.insert(list_id, list);
        }
    }

    #[inline]
    fn resolve_addr(&self, arg24: u32) -> u32 {
        (self.base | arg24).wrapping_add(self.offset_addr)
    }

    fn load_clut(&mut self, blocks: usize, memory: &MemoryBus) {
        if blocks == 0 {
            return;
        }
        let entries = match self.clut_format {
            3 => blocks * 8,
            _ => blocks * 16,
        };
        if self.clut_data.len() < entries {
            self.clut_data.resize(entries, 0);
        }
        for i in 0..entries {
            self.clut_data[i] = match self.clut_format {
                0 => decode_5650(memory.read_u16(self.clut_addr.wrapping_add((i * 2) as u32))),
                1 => decode_5551(memory.read_u16(self.clut_addr.wrapping_add((i * 2) as u32))),
                2 => decode_4444(memory.read_u16(self.clut_addr.wrapping_add((i * 2) as u32))),
                _ => memory.read_u32(self.clut_addr.wrapping_add((i * 4) as u32)),
            };
        }
    }

    fn draw_primitive(&mut self, prim_type: u8, count: usize, memory: &mut MemoryBus) {
        if count == 0 {
            return;
        }
        let vtype = self.regs[0x12] & 0x00FF_FFFF;
        let through = ((vtype >> 23) & 1) != 0;
        let idx_fmt = (vtype >> 11) & 3;
        let count_clamped = count.min(4096);

        let stride = vertex_stride_bytes(vtype);
        if stride == 0 {
            return;
        }

        let mut verts = Vec::with_capacity(count_clamped);
        for i in 0..count_clamped {
            let v_idx = match idx_fmt {
                1 => memory.read_u8(self.iaddr.wrapping_add(i as u32)) as usize,
                2 => memory.read_u16(self.iaddr.wrapping_add((i * 2) as u32)) as usize,
                _ => i,
            };
            let v_addr = self.vaddr.wrapping_add((v_idx * stride) as u32);
            let mut v = read_vertex(vtype, v_addr, memory);
            if !through {
                v = self.transform_vertex(v);
            }
            verts.push(v);
        }

        if idx_fmt == 0 {
            self.vaddr = self.vaddr.wrapping_add((count * stride) as u32);
        }

        match prim_type {
            // POINTS
            0 => {
                for v in &verts {
                    self.plot_fragment(v.x.round() as i32, v.y.round() as i32, v.z as u16, [v.r, v.g, v.b, v.a], v.u, v.v, memory);
                }
            }
            // LINES
            1 => {
                for pair in verts.chunks_exact(2) {
                    self.raster_line(pair[0], pair[1], memory);
                }
            }
            // LINE_STRIP
            2 => {
                for win in verts.windows(2) {
                    self.raster_line(win[0], win[1], memory);
                }
            }
            // TRIANGLES
            3 => {
                for tri in verts.chunks_exact(3) {
                    self.raster_triangle(tri[0], tri[1], tri[2], through, memory);
                }
            }
            // TRIANGLE_STRIP
            4 => {
                for i in 0..verts.len().saturating_sub(2) {
                    if i % 2 == 0 {
                        self.raster_triangle(verts[i], verts[i + 1], verts[i + 2], through, memory);
                    } else {
                        self.raster_triangle(verts[i + 1], verts[i], verts[i + 2], through, memory);
                    }
                }
            }
            // TRIANGLE_FAN
            5 => {
                for i in 1..verts.len().saturating_sub(1) {
                    self.raster_triangle(verts[0], verts[i], verts[i + 1], through, memory);
                }
            }
            // SPRITES (2 vértices por rectángulo 2D alineado a ejes)
            6 => {
                for pair in verts.chunks_exact(2) {
                    self.raster_sprite(pair[0], pair[1], through, memory);
                }
            }
            _ => {}
        }
    }

    fn transform_vertex(&self, v: DecodedVertex) -> DecodedVertex {
        let vw = mul_mat4_vec3(&self.world_mtx, v.x, v.y, v.z);
        let vv = mul_mat4_vec4(&self.view_mtx, vw);
        let vp = mul_mat4_vec4(&self.proj_mtx, vv);
        let inv_w = if vp[3].abs() > 1e-6 { 1.0 / vp[3] } else { 1.0 };
        let ndc_x = vp[0] * inv_w;
        let ndc_y = vp[1] * inv_w;
        let ndc_z = vp[2] * inv_w;

        let sx = ndc_x * self.vp_xscale + (self.vp_xpos - self.offset_x);
        let sy = ndc_y * self.vp_yscale + (self.vp_ypos - self.offset_y);
        let sz = (ndc_z * self.vp_zscale + self.vp_zpos).clamp(0.0, 65535.0);

        DecodedVertex {
            x: sx,
            y: sy,
            z: sz,
            w: inv_w,
            ..v
        }
    }

    fn raster_line(&self, a: DecodedVertex, b: DecodedVertex, memory: &mut MemoryBus) {
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let steps = dx.abs().max(dy.abs()).ceil().clamp(1.0, 1024.0) as usize;
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let x = (a.x + dx * t).round() as i32;
            let y = (a.y + dy * t).round() as i32;
            let z = (a.z + (b.z - a.z) * t).clamp(0.0, 65535.0) as u16;
            let col = lerp_color([a.r, a.g, a.b, a.a], [b.r, b.g, b.b, b.a], t);
            self.plot_fragment(x, y, z, col, a.u + (b.u - a.u) * t, a.v + (b.v - a.v) * t, memory);
        }
    }

    fn raster_sprite(
        &self,
        v0: DecodedVertex,
        v1: DecodedVertex,
        through: bool,
        memory: &mut MemoryBus,
    ) {
        let x0 = v0.x.min(v1.x).floor() as i32;
        let x1 = v0.x.max(v1.x).ceil() as i32;
        let y0 = v0.y.min(v1.y).floor() as i32;
        let y1 = v0.y.max(v1.y).ceil() as i32;

        let min_x = x0.max(self.scissor_x1).max(0);
        let max_x = x1.min(self.scissor_x2 + 1).min(SCREEN_WIDTH as i32);
        let min_y = y0.max(self.scissor_y1).max(0);
        let max_y = y1.min(self.scissor_y2 + 1).min(SCREEN_HEIGHT as i32);

        let dx = (v1.x - v0.x).abs().max(1.0);
        let dy = (v1.y - v0.y).abs().max(1.0);
        let z = v1.z.clamp(0.0, 65535.0) as u16;
        let col = [v1.r, v1.g, v1.b, v1.a];

        for y in min_y..max_y {
            let ty = ((y as f32) - v0.y.min(v1.y)) / dy;
            let v_coord = if through {
                v0.v + (v1.v - v0.v) * ty
            } else {
                (v0.v + (v1.v - v0.v) * ty) * (self.tex_height[0] as f32)
            };
            for x in min_x..max_x {
                let tx = ((x as f32) - v0.x.min(v1.x)) / dx;
                let u_coord = if through {
                    v0.u + (v1.u - v0.u) * tx
                } else {
                    (v0.u + (v1.u - v0.u) * tx) * (self.tex_width[0] as f32)
                };
                self.plot_fragment(x, y, z, col, u_coord, v_coord, memory);
            }
        }
    }

    fn raster_triangle(
        &self,
        a: DecodedVertex,
        b: DecodedVertex,
        c: DecodedVertex,
        through: bool,
        memory: &mut MemoryBus,
    ) {
        let min_x = a.x.min(b.x).min(c.x).floor() as i32;
        let max_x = a.x.max(b.x).max(c.x).ceil() as i32;
        let min_y = a.y.min(b.y).min(c.y).floor() as i32;
        let max_y = a.y.max(b.y).max(c.y).ceil() as i32;

        let cx0 = min_x.max(self.scissor_x1).max(0);
        let cx1 = max_x.min(self.scissor_x2).min((SCREEN_WIDTH as i32) - 1);
        let cy0 = min_y.max(self.scissor_y1).max(0);
        let cy1 = max_y.min(self.scissor_y2).min((SCREEN_HEIGHT as i32) - 1);

        let area = edge_fn(a.x, a.y, b.x, b.y, c.x, c.y);
        if area.abs() < 1e-4 {
            return;
        }
        let inv_area = 1.0 / area;

        for y in cy0..=cy1 {
            let py = y as f32 + 0.5;
            for x in cx0..=cx1 {
                let px = x as f32 + 0.5;
                let w0 = edge_fn(b.x, b.y, c.x, c.y, px, py) * inv_area;
                let w1 = edge_fn(c.x, c.y, a.x, a.y, px, py) * inv_area;
                let w2 = edge_fn(a.x, a.y, b.x, b.y, px, py) * inv_area;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }

                let z = (w0 * a.z + w1 * b.z + w2 * c.z).clamp(0.0, 65535.0) as u16;
                let col = [
                    (w0 * a.r as f32 + w1 * b.r as f32 + w2 * c.r as f32).clamp(0.0, 255.0) as u8,
                    (w0 * a.g as f32 + w1 * b.g as f32 + w2 * c.g as f32).clamp(0.0, 255.0) as u8,
                    (w0 * a.b as f32 + w1 * b.b as f32 + w2 * c.b as f32).clamp(0.0, 255.0) as u8,
                    (w0 * a.a as f32 + w1 * b.a as f32 + w2 * c.a as f32).clamp(0.0, 255.0) as u8,
                ];
                let raw_u = w0 * a.u + w1 * b.u + w2 * c.u;
                let raw_v = w0 * a.v + w1 * b.v + w2 * c.v;
                let (u, v) = if through {
                    (raw_u, raw_v)
                } else {
                    (raw_u * self.tex_width[0] as f32, raw_v * self.tex_height[0] as f32)
                };
                self.plot_fragment(x, y, z, col, u, v, memory);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn plot_fragment(
        &self,
        x: i32,
        y: i32,
        z: u16,
        mut color: [u8; 4],
        u: f32,
        v: f32,
        memory: &mut MemoryBus,
    ) {
        if x < self.scissor_x1
            || x > self.scissor_x2
            || y < self.scissor_y1
            || y > self.scissor_y2
            || x < 0
            || y < 0
            || x >= SCREEN_WIDTH as i32
            || y >= SCREEN_HEIGHT as i32
        {
            return;
        }

        if !self.clear_mode && self.tex_enable && self.tex_base[0] != 0 {
            let texel = self.sample_texture(u, v, memory);
            color = match self.tex_func {
                // MODULATE
                0 => [
                    ((color[0] as u16 * texel[0] as u16) / 255) as u8,
                    ((color[1] as u16 * texel[1] as u16) / 255) as u8,
                    ((color[2] as u16 * texel[2] as u16) / 255) as u8,
                    ((color[3] as u16 * texel[3] as u16) / 255) as u8,
                ],
                // DECAL
                1 => {
                    let ta = texel[3] as u16;
                    let ia = 255 - ta;
                    [
                        ((texel[0] as u16 * ta + color[0] as u16 * ia) / 255) as u8,
                        ((texel[1] as u16 * ta + color[1] as u16 * ia) / 255) as u8,
                        ((texel[2] as u16 * ta + color[2] as u16 * ia) / 255) as u8,
                        color[3],
                    ]
                }
                // REPLACE
                3 => texel,
                // ADD
                4 => [
                    color[0].saturating_add(texel[0]),
                    color[1].saturating_add(texel[1]),
                    color[2].saturating_add(texel[2]),
                    ((color[3] as u16 * texel[3] as u16) / 255) as u8,
                ],
                _ => texel,
            };
        }

        if !self.clear_mode && self.alpha_test {
            let a = color[3] & self.alpha_mask;
            let r = self.alpha_ref & self.alpha_mask;
            let pass = match self.alpha_func {
                0 => false,
                1 => true,
                2 => a == r,
                3 => a != r,
                4 => a < r,
                5 => a <= r,
                6 => a > r,
                _ => a >= r,
            };
            if !pass {
                return;
            }
        }

        let z_off = ((y as usize) * self.zbw + (x as usize)) * 2;
        let z_addr = self.zbp.wrapping_add(z_off as u32);
        if self.clear_mode {
            if (self.clear_flags & 0x04) != 0 {
                memory.write_u16(z_addr, z);
            }
        } else if self.depth_test {
            let cur_z = memory.read_u16(z_addr);
            let pass = match self.depth_func {
                0 => false,
                1 => true,
                2 => z == cur_z,
                3 => z != cur_z,
                4 => z < cur_z,
                5 => z <= cur_z,
                6 => z > cur_z,
                _ => z >= cur_z,
            };
            if !pass {
                return;
            }
            if !self.depth_write_mask {
                memory.write_u16(z_addr, z);
            }
        }

        let pixel_idx = (y as usize) * self.fbw + (x as usize);
        let fb_addr = self
            .fbp
            .wrapping_add((pixel_idx * self.psm.bytes_per_pixel()) as u32);

        if !self.clear_mode && self.alpha_blend {
            let dst = read_fb_pixel(fb_addr, self.psm, memory);
            color = blend_colors(color, dst, self.blend_op, self.blend_src, self.blend_dst, self.blend_sfix, self.blend_dfix);
        }

        if !self.clear_mode || (self.clear_flags & 0x01) != 0 {
            write_fb_pixel(fb_addr, self.psm, color, memory);
        }
    }

    fn sample_texture(&self, u: f32, v: f32, memory: &MemoryBus) -> [u8; 4] {
        let w = self.tex_width[0].max(1);
        let h = self.tex_height[0].max(1);
        let stride = self.tex_stride[0].max(1);
        let tx = (u.floor() as isize).rem_euclid(w as isize) as usize;
        let ty = (v.floor() as isize).rem_euclid(h as isize) as usize;

        let addr = self.tex_base[0];
        let bpp_bits = match self.tex_format {
            4 => 4,
            5 => 8,
            0 | 1 | 2 | 6 => 16,
            _ => 32,
        };

        let byte_off = if self.tex_swizzle {
            let row_bytes = (stride * bpp_bits) / 8;
            let x_bytes = (tx * bpp_bits) / 8;
            let bx = x_bytes >> 4;
            let by = ty >> 3;
            let pitch_blocks = (row_bytes >> 4).max(1);
            let block_idx = by * pitch_blocks + bx;
            block_idx * 128 + ((ty & 7) * 16) + (x_bytes & 15)
        } else {
            let pix = ty * stride + tx;
            (pix * bpp_bits) / 8
        };

        match self.tex_format {
            0 => decode_5650_bytes(memory.read_u16(addr.wrapping_add(byte_off as u32))),
            1 => decode_5551_bytes(memory.read_u16(addr.wrapping_add(byte_off as u32))),
            2 => decode_4444_bytes(memory.read_u16(addr.wrapping_add(byte_off as u32))),
            3 => memory.read_u32(addr.wrapping_add(byte_off as u32)).to_le_bytes(),
            4 => {
                let raw = memory.read_u8(addr.wrapping_add(byte_off as u32));
                let nibble = if (tx & 1) == 0 { raw & 0x0F } else { raw >> 4 };
                self.lookup_clut(nibble as u32)
            }
            5 => {
                let idx = memory.read_u8(addr.wrapping_add(byte_off as u32));
                self.lookup_clut(idx as u32)
            }
            _ => [255, 255, 255, 255],
        }
    }

    fn lookup_clut(&self, raw_idx: u32) -> [u8; 4] {
        let idx = (((raw_idx >> self.clut_shift) & self.clut_mask as u32) as usize)
            .wrapping_add(self.clut_offset as usize);
        let packed = self.clut_data.get(idx).copied().unwrap_or(0xFFFF_FFFF);
        packed.to_le_bytes()
    }
}

#[inline]
fn f24_to_f32(arg24: u32) -> f32 {
    f32::from_bits(arg24 << 8)
}

fn identity_4x4() -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
    ]
}

fn mul_mat4_vec3(m: &[f32; 16], x: f32, y: f32, z: f32) -> [f32; 4] {
    [
        m[0] * x + m[4] * y + m[8] * z + m[12],
        m[1] * x + m[5] * y + m[9] * z + m[13],
        m[2] * x + m[6] * y + m[10] * z + m[14],
        1.0,
    ]
}

fn mul_mat4_vec4(m: &[f32; 16], v: [f32; 4]) -> [f32; 4] {
    [
        m[0] * v[0] + m[4] * v[1] + m[8] * v[2] + m[12] * v[3],
        m[1] * v[0] + m[5] * v[1] + m[9] * v[2] + m[13] * v[3],
        m[2] * v[0] + m[6] * v[1] + m[10] * v[2] + m[14] * v[3],
        m[3] * v[0] + m[7] * v[1] + m[11] * v[2] + m[15] * v[3],
    ]
}

#[inline]
fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

fn lerp_color(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    let it = 1.0 - t;
    [
        (a[0] as f32 * it + b[0] as f32 * t) as u8,
        (a[1] as f32 * it + b[1] as f32 * t) as u8,
        (a[2] as f32 * it + b[2] as f32 * t) as u8,
        (a[3] as f32 * it + b[3] as f32 * t) as u8,
    ]
}

fn align_up(v: usize, align: usize) -> usize {
    (v + align - 1) & !(align - 1)
}

fn vertex_stride_bytes(vtype: u32) -> usize {
    let tex = vtype & 3;
    let col = (vtype >> 2) & 7;
    let nrm = (vtype >> 5) & 3;
    let pos = (vtype >> 7) & 3;
    let wt = (vtype >> 9) & 3;
    let wt_count = (((vtype >> 14) & 7) + 1) as usize;

    let mut off = 0usize;
    let mut max_align = 1usize;

    let push_field = |off: &mut usize, max_align: &mut usize, size: usize, align: usize| {
        if size > 0 {
            *off = align_up(*off, align);
            *off += size;
            *max_align = (*max_align).max(align);
        }
    };

    match wt {
        1 => push_field(&mut off, &mut max_align, wt_count, 1),
        2 => push_field(&mut off, &mut max_align, wt_count * 2, 2),
        3 => push_field(&mut off, &mut max_align, wt_count * 4, 4),
        _ => {}
    }
    match tex {
        1 => push_field(&mut off, &mut max_align, 2, 1),
        2 => push_field(&mut off, &mut max_align, 4, 2),
        3 => push_field(&mut off, &mut max_align, 8, 4),
        _ => {}
    }
    match col {
        4 | 5 | 6 => push_field(&mut off, &mut max_align, 2, 2),
        7 => push_field(&mut off, &mut max_align, 4, 4),
        _ => {}
    }
    match nrm {
        1 => push_field(&mut off, &mut max_align, 3, 1),
        2 => push_field(&mut off, &mut max_align, 6, 2),
        3 => push_field(&mut off, &mut max_align, 12, 4),
        _ => {}
    }
    match pos {
        1 => push_field(&mut off, &mut max_align, 3, 1),
        2 => push_field(&mut off, &mut max_align, 6, 2),
        3 => push_field(&mut off, &mut max_align, 12, 4),
        _ => {}
    }

    align_up(off, max_align)
}

fn read_vertex(vtype: u32, base_addr: u32, memory: &MemoryBus) -> DecodedVertex {
    let tex = vtype & 3;
    let col = (vtype >> 2) & 7;
    let nrm = (vtype >> 5) & 3;
    let pos = (vtype >> 7) & 3;
    let wt = (vtype >> 9) & 3;
    let wt_count = (((vtype >> 14) & 7) + 1) as usize;
    let through = ((vtype >> 23) & 1) != 0;

    let mut off = 0usize;
    let mut out = DecodedVertex::default();

    match wt {
        1 => off += wt_count,
        2 => {
            off = align_up(off, 2) + wt_count * 2;
        }
        3 => {
            off = align_up(off, 4) + wt_count * 4;
        }
        _ => {}
    }

    match tex {
        1 => {
            let u = memory.read_u8(base_addr.wrapping_add(off as u32));
            let v = memory.read_u8(base_addr.wrapping_add(off as u32 + 1));
            out.u = if through { u as f32 } else { u as f32 / 128.0 };
            out.v = if through { v as f32 } else { v as f32 / 128.0 };
            off += 2;
        }
        2 => {
            off = align_up(off, 2);
            let u = memory.read_u16(base_addr.wrapping_add(off as u32));
            let v = memory.read_u16(base_addr.wrapping_add(off as u32 + 2));
            out.u = if through { (u as i16) as f32 } else { (u as i16) as f32 / 32768.0 };
            out.v = if through { (v as i16) as f32 } else { (v as i16) as f32 / 32768.0 };
            off += 4;
        }
        3 => {
            off = align_up(off, 4);
            out.u = f32::from_bits(memory.read_u32(base_addr.wrapping_add(off as u32)));
            out.v = f32::from_bits(memory.read_u32(base_addr.wrapping_add(off as u32 + 4)));
            off += 8;
        }
        _ => {}
    }

    match col {
        4 => {
            off = align_up(off, 2);
            let c = decode_5650_bytes(memory.read_u16(base_addr.wrapping_add(off as u32)));
            out.r = c[0];
            out.g = c[1];
            out.b = c[2];
            out.a = c[3];
            off += 2;
        }
        5 => {
            off = align_up(off, 2);
            let c = decode_5551_bytes(memory.read_u16(base_addr.wrapping_add(off as u32)));
            out.r = c[0];
            out.g = c[1];
            out.b = c[2];
            out.a = c[3];
            off += 2;
        }
        6 => {
            off = align_up(off, 2);
            let c = decode_4444_bytes(memory.read_u16(base_addr.wrapping_add(off as u32)));
            out.r = c[0];
            out.g = c[1];
            out.b = c[2];
            out.a = c[3];
            off += 2;
        }
        7 => {
            off = align_up(off, 4);
            let c = memory.read_u32(base_addr.wrapping_add(off as u32)).to_le_bytes();
            out.r = c[0];
            out.g = c[1];
            out.b = c[2];
            out.a = c[3];
            off += 4;
        }
        _ => {}
    }

    match nrm {
        1 => off += 3,
        2 => {
            off = align_up(off, 2) + 6;
        }
        3 => {
            off = align_up(off, 4) + 12;
        }
        _ => {}
    }

    match pos {
        1 => {
            let x = memory.read_u8(base_addr.wrapping_add(off as u32)) as i8;
            let y = memory.read_u8(base_addr.wrapping_add(off as u32 + 1)) as i8;
            let z = memory.read_u8(base_addr.wrapping_add(off as u32 + 2)) as i8;
            out.x = if through { x as f32 } else { x as f32 / 128.0 };
            out.y = if through { y as f32 } else { y as f32 / 128.0 };
            out.z = if through { z as f32 } else { z as f32 / 128.0 };
        }
        2 => {
            off = align_up(off, 2);
            let x = memory.read_u16(base_addr.wrapping_add(off as u32)) as i16;
            let y = memory.read_u16(base_addr.wrapping_add(off as u32 + 2)) as i16;
            let z = memory.read_u16(base_addr.wrapping_add(off as u32 + 4)) as i16;
            out.x = if through { x as f32 } else { x as f32 / 32768.0 };
            out.y = if through { y as f32 } else { y as f32 / 32768.0 };
            out.z = if through { z as f32 } else { z as f32 / 32768.0 };
        }
        3 => {
            off = align_up(off, 4);
            out.x = f32::from_bits(memory.read_u32(base_addr.wrapping_add(off as u32)));
            out.y = f32::from_bits(memory.read_u32(base_addr.wrapping_add(off as u32 + 4)));
            out.z = f32::from_bits(memory.read_u32(base_addr.wrapping_add(off as u32 + 8)));
        }
        _ => {}
    }

    out
}

#[inline]
fn decode_5650_bytes(px: u16) -> [u8; 4] {
    let r = ((px & 0x001F) << 3) as u8;
    let g = (((px >> 5) & 0x003F) << 2) as u8;
    let b = (((px >> 11) & 0x001F) << 3) as u8;
    [r | (r >> 5), g | (g >> 6), b | (b >> 5), 0xFF]
}

#[inline]
fn decode_5650(px: u16) -> u32 {
    u32::from_le_bytes(decode_5650_bytes(px))
}

#[inline]
fn decode_5551_bytes(px: u16) -> [u8; 4] {
    let r = ((px & 0x001F) << 3) as u8;
    let g = (((px >> 5) & 0x001F) << 3) as u8;
    let b = (((px >> 10) & 0x001F) << 3) as u8;
    let a = if (px & 0x8000) != 0 { 0xFF } else { 0x00 };
    [r | (r >> 5), g | (g >> 5), b | (b >> 5), a]
}

#[inline]
fn decode_5551(px: u16) -> u32 {
    u32::from_le_bytes(decode_5551_bytes(px))
}

#[inline]
fn decode_4444_bytes(px: u16) -> [u8; 4] {
    let r = ((px & 0x000F) * 17) as u8;
    let g = (((px >> 4) & 0x000F) * 17) as u8;
    let b = (((px >> 8) & 0x000F) * 17) as u8;
    let a = (((px >> 12) & 0x000F) * 17) as u8;
    [r, g, b, a]
}

#[inline]
fn decode_4444(px: u16) -> u32 {
    u32::from_le_bytes(decode_4444_bytes(px))
}

fn read_fb_pixel(addr: u32, psm: PixelFormat, memory: &MemoryBus) -> [u8; 4] {
    match psm {
        PixelFormat::Rgb565 => decode_5650_bytes(memory.read_u16(addr)),
        PixelFormat::Rgba5551 => decode_5551_bytes(memory.read_u16(addr)),
        PixelFormat::Rgba4444 => decode_4444_bytes(memory.read_u16(addr)),
        PixelFormat::Rgba8888 => memory.read_u32(addr).to_le_bytes(),
    }
}

fn write_fb_pixel(addr: u32, psm: PixelFormat, c: [u8; 4], memory: &mut MemoryBus) {
    match psm {
        PixelFormat::Rgb565 => {
            let v = ((c[0] as u16 >> 3) & 0x1F)
                | (((c[1] as u16 >> 2) & 0x3F) << 5)
                | (((c[2] as u16 >> 3) & 0x1F) << 11);
            memory.write_u16(addr, v);
        }
        PixelFormat::Rgba5551 => {
            let a = if c[3] >= 128 { 0x8000 } else { 0 };
            let v = ((c[0] as u16 >> 3) & 0x1F)
                | (((c[1] as u16 >> 3) & 0x1F) << 5)
                | (((c[2] as u16 >> 3) & 0x1F) << 10)
                | a;
            memory.write_u16(addr, v);
        }
        PixelFormat::Rgba4444 => {
            let v = ((c[0] as u16 >> 4) & 0xF)
                | (((c[1] as u16 >> 4) & 0xF) << 4)
                | (((c[2] as u16 >> 4) & 0xF) << 8)
                | (((c[3] as u16 >> 4) & 0xF) << 12);
            memory.write_u16(addr, v);
        }
        PixelFormat::Rgba8888 => {
            memory.write_u32(addr, u32::from_le_bytes(c));
        }
    }
}

fn blend_factor(factor_mode: u8, src: [u8; 4], dst: [u8; 4], fix: u32) -> [f32; 3] {
    match factor_mode {
        0 => [dst[0] as f32 / 255.0, dst[1] as f32 / 255.0, dst[2] as f32 / 255.0],
        1 => [1.0 - dst[0] as f32 / 255.0, 1.0 - dst[1] as f32 / 255.0, 1.0 - dst[2] as f32 / 255.0],
        2 => {
            let a = src[3] as f32 / 255.0;
            [a, a, a]
        }
        3 => {
            let a = 1.0 - (src[3] as f32 / 255.0);
            [a, a, a]
        }
        4 => {
            let a = dst[3] as f32 / 255.0;
            [a, a, a]
        }
        5 => {
            let a = 1.0 - (dst[3] as f32 / 255.0);
            [a, a, a]
        }
        _ => {
            let f = fix.to_le_bytes();
            [f[0] as f32 / 255.0, f[1] as f32 / 255.0, f[2] as f32 / 255.0]
        }
    }
}

fn blend_colors(
    src: [u8; 4],
    dst: [u8; 4],
    op: u8,
    src_mode: u8,
    dst_mode: u8,
    sfix: u32,
    dfix: u32,
) -> [u8; 4] {
    let sf = blend_factor(src_mode, src, dst, sfix);
    let df = blend_factor(dst_mode, src, dst, dfix);
    let mut out = [src[0], src[1], src[2], src[3]];
    for i in 0..3 {
        let s = src[i] as f32 * sf[i];
        let d = dst[i] as f32 * df[i];
        let val = match op {
            0 => s + d,
            1 => s - d,
            2 => d - s,
            3 => (src[i] as f32).min(dst[i] as f32),
            4 => (src[i] as f32).max(dst[i] as f32),
            _ => s + d,
        };
        out[i] = val.clamp(0.0, 255.0) as u8;
    }
    out[3] = dst[3].max(src[3]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::USER_MEMORY_BASE;

    #[test]
    fn ge_renders_through_sprite_to_vram_framebuffer() {
        let mut bus = MemoryBus::new();
        let mut ge = GeEngine::new();
        bus.set_framebuffer(VRAM_BASE, 512, PixelFormat::Rgba8888);

        // Vértices THROUGH (color RGBA8888 + posición s16x3):
        // v0 = (10, 20), v1 = (40, 50) verde sólido (0xFF00FF00 en ABGR)
        let v_addr = USER_MEMORY_BASE + 0x1000;
        let color_green = u32::from_le_bytes([0x10, 0xE0, 0x30, 0xFF]);
        bus.write_u32(v_addr, color_green);
        bus.write_u16(v_addr + 4, 10);
        bus.write_u16(v_addr + 6, 20);
        bus.write_u16(v_addr + 8, 0);

        bus.write_u32(v_addr + 12, color_green);
        bus.write_u16(v_addr + 16, 40);
        bus.write_u16(v_addr + 18, 50);
        bus.write_u16(v_addr + 20, 0);

        // Display list en RAM: FBP, FBW, PSM, VTYPE(through|col8888|pos16), VADDR, PRIM(SPRITE, 2), FINISH, END
        let dl_addr = USER_MEMORY_BASE + 0x2000;
        let vtype_val = (1 << 23) | (7 << 2) | (2 << 7); // through | RGBA8888 | pos i16
        let cmds = [
            (0x9Cu32 << 24) | (VRAM_BASE & 0x00FF_FFFF),
            (0x9Du32 << 24) | ((VRAM_BASE >> 8) & 0x00FF_0000) | 512,
            (0xD2u32 << 24) | 3, // RGBA8888
            (0x10u32 << 24) | ((USER_MEMORY_BASE >> 8) & 0x000F_0000),
            (0x12u32 << 24) | vtype_val,
            (0x01u32 << 24) | (v_addr & 0x00FF_FFFF),
            (0x04u32 << 24) | (6 << 16) | 2, // SPRITES, 2 verts
            0x0F00_0000, // FINISH
            0x0C00_0000, // END
        ];
        for (i, w) in cmds.iter().enumerate() {
            bus.write_u32(dl_addr + (i as u32) * 4, *w);
        }

        let list_id = ge.enqueue_list(dl_addr, 0, -1, false, &mut bus);
        assert_eq!(ge.list_sync(list_id, 0, &mut bus), GeListStatus::Done as i32);

        let mut rgba = vec![0u8; SCREEN_WIDTH * SCREEN_HEIGHT * 4];
        bus.copy_vram_rgba_480x272(&mut rgba);
        let px_off = (30 * SCREEN_WIDTH + 25) * 4;
        assert_eq!(&rgba[px_off..px_off + 4], &[0x10, 0xE0, 0x30, 0xFF]);
    }
}
