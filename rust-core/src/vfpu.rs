//! Coprocesador vectorial VFPU (COP2) de la arquitectura Allegrex (128 registros de 32 bits
//! organizados como 8 matrices de 4x4 flotantes, prefijos S/T/D, operaciones vectoriales,
//! productos punto, multiplicación de matrices 4x4/3x3/2x2 y cargas/almacenamientos quad).

use crate::memory::MemoryBus;

/// Prefijo de lectura para fuentes VFPU (`vpfxs` / `vpfxt`).
#[derive(Debug, Clone, Copy)]
pub struct VfpuSrcPrefix {
    pub swizzle: [u8; 4],
    pub abs: [bool; 4],
    pub neg: [bool; 4],
    pub is_const: [bool; 4],
}

impl Default for VfpuSrcPrefix {
    fn default() -> Self {
        Self {
            swizzle: [0, 1, 2, 3],
            abs: [false; 4],
            neg: [false; 4],
            is_const: [false; 4],
        }
    }
}

/// Prefijo de destino para escritura VFPU (`vpfxd`).
#[derive(Debug, Clone, Copy, Default)]
pub struct VfpuDestPrefix {
    pub sat: [u8; 4],
    pub mask: [bool; 4],
}

/// Estado completo de la unidad vectorial VFPU (COP2).
#[derive(Debug, Clone)]
pub struct VfpuState {
    /// 8 matrices x 4 columnas x 4 filas = 128 registros flotantes de 32 bits.
    pub regs: [f32; 128],
    /// Banderas de condición `CC[0..6]` actualizadas por `vcmp`.
    pub cc: [bool; 6],
    pub pfx_s: VfpuSrcPrefix,
    pub pfx_t: VfpuSrcPrefix,
    pub pfx_d: VfpuDestPrefix,
    pub pfx_s_enabled: bool,
    pub pfx_t_enabled: bool,
    pub pfx_d_enabled: bool,
    pub rng_state: u32,
}

impl Default for VfpuState {
    fn default() -> Self {
        Self::new()
    }
}

impl VfpuState {
    pub fn new() -> Self {
        Self {
            regs: [0.0; 128],
            cc: [false; 6],
            pfx_s: VfpuSrcPrefix::default(),
            pfx_t: VfpuSrcPrefix::default(),
            pfx_d: VfpuDestPrefix::default(),
            pfx_s_enabled: false,
            pfx_t_enabled: false,
            pfx_d_enabled: false,
            rng_state: 0x3F80_0001,
        }
    }

    pub fn reset(&mut self) {
        self.regs.fill(0.0);
        self.cc = [false; 6];
        self.clear_prefixes();
    }

    #[inline]
    pub fn clear_prefixes(&mut self) {
        self.pfx_s_enabled = false;
        self.pfx_t_enabled = false;
        self.pfx_d_enabled = false;
    }

    #[inline]
    pub fn reg_index(mtx: usize, col: usize, row: usize) -> usize {
        ((mtx & 7) << 4) | ((col & 3) << 2) | (row & 3)
    }

    /// Decodifica una dirección de registro de 7 bits para tamaño `size` (1, 2, 3 o 4).
    pub fn resolve_vec_indices(reg: u32, size: usize) -> [usize; 4] {
        let mtx = ((reg >> 2) & 7) as usize;
        let idx = (reg & 3) as usize;
        let fsl = ((reg >> 5) & 3) as usize;

        if size == 1 {
            let base = Self::reg_index(mtx, fsl, idx);
            return [base, base, base, base];
        }

        let transpose = (reg & 0x20) != 0;
        let offset = if (reg & 0x40) != 0 {
            if size == 3 { 1 } else { 2 }
        } else {
            0
        };

        let mut out = [0usize; 4];
        for (i, slot) in out.iter_mut().enumerate().take(size) {
            let (col, row) = if transpose {
                ((offset + i) & 3, idx)
            } else {
                (idx, (offset + i) & 3)
            };
            *slot = Self::reg_index(mtx, col, row);
        }
        out
    }

    fn read_raw_vec(&self, reg: u32, size: usize) -> [f32; 4] {
        let indices = Self::resolve_vec_indices(reg, size);
        let mut out = [0.0f32; 4];
        for i in 0..size {
            out[i] = self.regs[indices[i]];
        }
        out
    }

    fn apply_src_prefix(raw: [f32; 4], size: usize, pfx: &VfpuSrcPrefix, enabled: bool) -> [f32; 4] {
        if !enabled {
            return raw;
        }
        let mut out = [0.0f32; 4];
        for i in 0..size {
            let val = if pfx.is_const[i] {
                let c = match pfx.swizzle[i] {
                    0 => 0.0,
                    1 => 1.0,
                    2 => 2.0,
                    3 => 0.5,
                    _ => 0.0,
                };
                if pfx.abs[i] {
                    match pfx.swizzle[i] {
                        0 => 3.0,
                        1 => 1.0 / 3.0,
                        2 => 1.0 / 4.0,
                        3 => 1.0 / 6.0,
                        _ => 0.0,
                    }
                } else {
                    c
                }
            } else {
                let mut v = raw[(pfx.swizzle[i] as usize).min(size - 1)];
                if pfx.abs[i] {
                    v = v.abs();
                }
                v
            };
            out[i] = if pfx.neg[i] { -val } else { val };
        }
        out
    }

    pub fn read_s(&self, reg: u32, size: usize) -> [f32; 4] {
        let raw = self.read_raw_vec(reg, size);
        Self::apply_src_prefix(raw, size, &self.pfx_s, self.pfx_s_enabled)
    }

    pub fn read_t(&self, reg: u32, size: usize) -> [f32; 4] {
        let raw = self.read_raw_vec(reg, size);
        Self::apply_src_prefix(raw, size, &self.pfx_t, self.pfx_t_enabled)
    }

    pub fn write_d(&mut self, reg: u32, size: usize, vals: [f32; 4]) {
        let indices = Self::resolve_vec_indices(reg, size);
        for (i, &idx) in indices.iter().enumerate().take(size) {
            if self.pfx_d_enabled && self.pfx_d.mask[i] {
                continue;
            }
            let mut v = vals[i];
            if self.pfx_d_enabled {
                v = match self.pfx_d.sat[i] {
                    1 => v.clamp(0.0, 1.0),
                    3 => v.clamp(-1.0, 1.0),
                    _ => v,
                };
            }
            self.regs[idx] = v;
        }
    }

    /// Tamaño vectorial (1, 2, 3 o 4) codificado en los bits 15 y 7 de instrucciones VFPU.
    #[inline]
    pub fn vector_size(instr: u32) -> usize {
        let b7 = (instr >> 7) & 1;
        let b15 = (instr >> 15) & 1;
        ((b15 << 1) | b7) as usize + 1
    }

    pub fn lv_s(&mut self, vt: u32, addr: u32, memory: &MemoryBus) {
        let indices = Self::resolve_vec_indices(vt, 1);
        self.regs[indices[0]] = f32::from_bits(memory.read_u32(addr));
    }

    pub fn sv_s(&self, vt: u32, addr: u32, memory: &mut MemoryBus) {
        let indices = Self::resolve_vec_indices(vt, 1);
        memory.write_u32(addr, self.regs[indices[0]].to_bits());
    }

    pub fn lv_q(&mut self, vt: u32, addr: u32, memory: &MemoryBus) {
        let aligned = addr & !0xF;
        let indices = Self::resolve_vec_indices(vt, 4);
        for (i, &idx) in indices.iter().enumerate() {
            self.regs[idx] = f32::from_bits(memory.read_u32(aligned.wrapping_add((i * 4) as u32)));
        }
    }

    pub fn sv_q(&self, vt: u32, addr: u32, memory: &mut MemoryBus) {
        let aligned = addr & !0xF;
        let indices = Self::resolve_vec_indices(vt, 4);
        for (i, &idx) in indices.iter().enumerate() {
            memory.write_u32(aligned.wrapping_add((i * 4) as u32), self.regs[idx].to_bits());
        }
    }

    pub fn lvl_q(&mut self, vt: u32, addr: u32, memory: &MemoryBus) {
        let offset = ((addr >> 2) & 3) as usize;
        let aligned = addr & !0xF;
        let indices = Self::resolve_vec_indices(vt, 4);
        for i in 0..=(3 - offset) {
            let word = memory.read_u32(aligned.wrapping_add((i * 4) as u32));
            self.regs[indices[offset + i]] = f32::from_bits(word);
        }
    }

    pub fn lvr_q(&mut self, vt: u32, addr: u32, memory: &MemoryBus) {
        let offset = ((addr >> 2) & 3) as usize;
        let aligned = addr & !0xF;
        let indices = Self::resolve_vec_indices(vt, 4);
        for i in 0..=offset {
            let word = memory.read_u32(aligned.wrapping_add(((3 - i) * 4) as u32));
            self.regs[indices[offset - i]] = f32::from_bits(word);
        }
    }

    pub fn svl_q(&self, vt: u32, addr: u32, memory: &mut MemoryBus) {
        let offset = ((addr >> 2) & 3) as usize;
        let aligned = addr & !0xF;
        let indices = Self::resolve_vec_indices(vt, 4);
        for i in 0..=(3 - offset) {
            memory.write_u32(
                aligned.wrapping_add((i * 4) as u32),
                self.regs[indices[offset + i]].to_bits(),
            );
        }
    }

    pub fn svr_q(&self, vt: u32, addr: u32, memory: &mut MemoryBus) {
        let offset = ((addr >> 2) & 3) as usize;
        let aligned = addr & !0xF;
        let indices = Self::resolve_vec_indices(vt, 4);
        for i in 0..=offset {
            memory.write_u32(
                aligned.wrapping_add(((3 - i) * 4) as u32),
                self.regs[indices[offset - i]].to_bits(),
            );
        }
    }

    /// Lee un registro de control VFPU (`MFVC`).
    pub fn read_control(&self, idx: u32) -> u32 {
        match idx {
            131 => {
                // VCR (VFPU Condition Register): bits 0..5 = cc[0..5]
                let mut mask = 0u32;
                for (i, &c) in self.cc.iter().enumerate() {
                    if c {
                        mask |= 1 << i;
                    }
                }
                mask
            }
            136 => self.rng_state,
            _ => 0,
        }
    }

    /// Escribe un registro de control VFPU (`MTVC`).
    pub fn write_control(&mut self, idx: u32, val: u32) {
        match idx {
            131 => {
                for (i, c) in self.cc.iter_mut().enumerate() {
                    *c = (val & (1 << i)) != 0;
                }
            }
            136 => self.rng_state = val,
            _ => {}
        }
    }

    /// Ejecuta `VFPU0` (opcode `0x18`): `vadd`, `vsub`, `vsbn`, `vdiv`.
    pub fn exec_vfpu0(&mut self, instr: u32) {
        let op = (instr >> 23) & 7;
        let size = Self::vector_size(instr);
        let vs = (instr >> 8) & 0x7F;
        let vt = (instr >> 16) & 0x7F;
        let vd = instr & 0x7F;

        let s = self.read_s(vs, size);
        let t = self.read_t(vt, size);
        let mut d = [0.0f32; 4];

        match op {
            0 => {
                for i in 0..size {
                    d[i] = s[i] + t[i];
                }
            }
            1 => {
                for i in 0..size {
                    d[i] = s[i] - t[i];
                }
            }
            2 => {
                // vsbn (scale by power of two)
                for i in 0..size {
                    let exp = t[i].to_bits() as i32;
                    d[i] = s[i] * (2.0f32).powi(exp.clamp(-126, 127));
                }
            }
            7 => {
                for i in 0..size {
                    d[i] = s[i] / t[i];
                }
            }
            _ => return,
        }
        self.write_d(vd, size, d);
        self.clear_prefixes();
    }

    /// Ejecuta `VFPU1` (opcode `0x19`): `vmul`, `vdot`, `vscl`, `vhdp`, `vcrs`, `vdet`.
    pub fn exec_vfpu1(&mut self, instr: u32) {
        let op = (instr >> 23) & 7;
        let size = Self::vector_size(instr);
        let vs = (instr >> 8) & 0x7F;
        let vt = (instr >> 16) & 0x7F;
        let vd = instr & 0x7F;

        let s = self.read_s(vs, size);
        match op {
            0 => {
                let t = self.read_t(vt, size);
                let mut d = [0.0f32; 4];
                for i in 0..size {
                    d[i] = s[i] * t[i];
                }
                self.write_d(vd, size, d);
            }
            1 => {
                // vdot: producto punto -> resultado escalar en vd
                let t = self.read_t(vt, size);
                let mut sum = 0.0f32;
                for i in 0..size {
                    sum += s[i] * t[i];
                }
                self.write_d(vd, 1, [sum, 0.0, 0.0, 0.0]);
            }
            2 => {
                // vscl: vector * escalar (vt es escalar .s)
                let t = self.read_t(vt, 1);
                let mut d = [0.0f32; 4];
                for i in 0..size {
                    d[i] = s[i] * t[0];
                }
                self.write_d(vd, size, d);
            }
            4 => {
                // vhdp: producto punto homogéneo (última componente de s asumida 1.0)
                let t = self.read_t(vt, size);
                let mut sum = 0.0f32;
                for i in 0..size.saturating_sub(1) {
                    sum += s[i] * t[i];
                }
                if size >= 1 {
                    sum += t[size - 1];
                }
                self.write_d(vd, 1, [sum, 0.0, 0.0, 0.0]);
            }
            5 => {
                // vcrs.t (componente parcial de producto cruz)
                let t = self.read_t(vt, 3);
                let d = [s[1] * t[2], s[2] * t[0], s[0] * t[1], 0.0];
                self.write_d(vd, 3, d);
            }
            7 => {
                // vdet.p
                let t = self.read_t(vt, 2);
                let det = s[0] * t[1] - s[1] * t[0];
                self.write_d(vd, 1, [det, 0.0, 0.0, 0.0]);
            }
            _ => {}
        }
        self.clear_prefixes();
    }

    /// Ejecuta `VFPU3` (opcode `0x1B`): `vcmp`, `vmin`, `vmax`, `vscmp`, `vsge`, `vslt`.
    pub fn exec_vfpu3(&mut self, instr: u32) {
        let op = (instr >> 23) & 7;
        let size = Self::vector_size(instr);
        let vs = (instr >> 8) & 0x7F;
        let vt = (instr >> 16) & 0x7F;
        let vd = instr & 0x7F;

        let s = self.read_s(vs, size);
        let t = self.read_t(vt, size);

        match op {
            0 => {
                // vcmp cond, vs, vt (cond = instr & 0xF)
                let cond = instr & 0xF;
                let mut any = false;
                let mut all = true;
                for i in 0..size {
                    let a = s[i];
                    let b = t[i];
                    let c = match cond {
                        0 => false,                                       // FL
                        1 => a == b,                                      // EQ
                        2 => a < b,                                       // LT
                        3 => a <= b,                                      // LE
                        4 => true,                                        // TR
                        5 => a != b,                                      // NE
                        6 => a >= b,                                      // GE
                        7 => a > b,                                       // GT
                        8 => a == 0.0,                                    // EZ
                        9 => a.abs() == 0.0 || b.abs() == 0.0,            // EN
                        10 => a.is_nan() || b.is_nan(),                   // EI
                        11 => a <= 0.0,                                   // ES
                        12 => a != 0.0,                                   // NZ
                        13 => !(a.is_nan() || b.is_nan()),                // NN
                        14 => a.is_finite() && b.is_finite(),             // NS
                        _ => true,
                    };
                    self.cc[i] = c;
                    any |= c;
                    all &= c;
                }
                self.cc[4] = any;
                self.cc[5] = all;
            }
            2 => {
                let mut d = [0.0f32; 4];
                for i in 0..size {
                    d[i] = s[i].min(t[i]);
                }
                self.write_d(vd, size, d);
            }
            3 => {
                let mut d = [0.0f32; 4];
                for i in 0..size {
                    d[i] = s[i].max(t[i]);
                }
                self.write_d(vd, size, d);
            }
            6 => {
                let mut d = [0.0f32; 4];
                for i in 0..size {
                    d[i] = if s[i] >= t[i] { 1.0 } else { 0.0 };
                }
                self.write_d(vd, size, d);
            }
            7 => {
                let mut d = [0.0f32; 4];
                for i in 0..size {
                    d[i] = if s[i] < t[i] { 1.0 } else { 0.0 };
                }
                self.write_d(vd, size, d);
            }
            _ => {}
        }
        self.clear_prefixes();
    }

    /// Ejecuta `VFPU4` (opcode `0x34`): operaciones unarias, trigonométricas, constantes y `vcmov`.
    pub fn exec_vfpu4(&mut self, instr: u32) {
        let size = Self::vector_size(instr);
        let vs = (instr >> 8) & 0x7F;
        let vd = instr & 0x7F;
        let sub = (instr >> 16) & 0x1F;
        let high = (instr >> 21) & 0x1F;

        if high == 0x00 {
            let s = self.read_s(vs, size);
            let mut d = [0.0f32; 4];
            match sub {
                0x00 => d = s, // vmov
                0x01 => {
                    for i in 0..size {
                        d[i] = s[i].abs();
                    }
                }
                0x02 => {
                    for i in 0..size {
                        d[i] = -s[i];
                    }
                }
                0x03 => {
                    // vidt
                    let col = (vd & 3) as usize;
                    for i in 0..size {
                        d[i] = if i == col { 1.0 } else { 0.0 };
                    }
                }
                0x04 => {
                    for i in 0..size {
                        d[i] = s[i].clamp(0.0, 1.0);
                    }
                }
                0x05 => {
                    for i in 0..size {
                        d[i] = s[i].clamp(-1.0, 1.0);
                    }
                }
                0x06 => d = [0.0; 4], // vzero
                0x07 => d = [1.0; 4], // vone
                0x10 => {
                    for i in 0..size {
                        d[i] = 1.0 / s[i];
                    }
                } // vrcp
                0x11 => {
                    for i in 0..size {
                        d[i] = 1.0 / s[i].sqrt();
                    }
                } // vrsq
                0x12 => {
                    let k = std::f32::consts::FRAC_PI_2;
                    for i in 0..size {
                        d[i] = (s[i] * k).sin();
                    }
                } // vsin
                0x13 => {
                    let k = std::f32::consts::FRAC_PI_2;
                    for i in 0..size {
                        d[i] = (s[i] * k).cos();
                    }
                } // vcos
                0x14 => {
                    for i in 0..size {
                        d[i] = s[i].exp2();
                    }
                } // vexp2
                0x15 => {
                    for i in 0..size {
                        d[i] = s[i].log2();
                    }
                } // vlog2
                0x16 => {
                    for i in 0..size {
                        d[i] = s[i].sqrt();
                    }
                } // vsqrt
                0x17 => {
                    let inv_k = 1.0 / std::f32::consts::FRAC_PI_2;
                    for i in 0..size {
                        d[i] = s[i].asin() * inv_k;
                    }
                } // vasin
                0x18 => {
                    for i in 0..size {
                        d[i] = -1.0 / s[i];
                    }
                } // vnrcp
                0x1A => {
                    let k = std::f32::consts::FRAC_PI_2;
                    for i in 0..size {
                        d[i] = -(s[i] * k).sin();
                    }
                } // vnsin
                _ => return,
            }
            self.write_d(vd, size, d);
            self.clear_prefixes();
            return;
        }

        if high == 0x01 {
            // Conversión entero <-> flotante y redondeos
            let s = self.read_s(vs, size);
            let mut d = [0.0f32; 4];
            let scale_bits = (instr >> 16) & 0x1F;
            match (instr >> 21) & 0x1F {
                0x01 => {
                    // vf2iz / vf2in / vi2f aproximado según subop
                    for i in 0..size {
                        d[i] = match sub {
                            0x10..=0x13 => f32::from_bits((s[i].round() as i32) as u32),
                            _ => (s[i].to_bits() as i32) as f32 / (1u32 << (scale_bits & 15)) as f32,
                        };
                    }
                    self.write_d(vd, size, d);
                }
                _ => {}
            }
            self.clear_prefixes();
            return;
        }

        if high == 0x05 {
            // vcmovt / vcmovf (bit 19 = false, bits 16..18 = cc_idx)
            let cc_idx = ((instr >> 16) & 7) as usize;
            let expect = (instr & (1 << 19)) == 0;
            let cond_val = if cc_idx < 6 { self.cc[cc_idx] } else { false };
            if cc_idx == 6 || cond_val == expect {
                let s = self.read_s(vs, size);
                self.write_d(vd, size, s);
            }
            self.clear_prefixes();
            return;
        }

        if high == 0x03 {
            // vcst (constantes matemáticas: 1=max, 2=sqrt(2), 3=sqrt(0.5), 4=2/sqrt(pi), 5=2/pi, 6=1/pi, 7=pi/4, 8=pi/2, 9=pi, 10=e, ...)
            let cst_idx = (instr >> 16) & 0x1F;
            let val = match cst_idx {
                1 => f32::MAX,
                2 => std::f32::consts::SQRT_2,
                3 => std::f32::consts::FRAC_1_SQRT_2,
                4 => std::f32::consts::FRAC_2_SQRT_PI,
                5 => std::f32::consts::FRAC_2_PI,
                6 => std::f32::consts::FRAC_1_PI,
                7 => std::f32::consts::FRAC_PI_4,
                8 => std::f32::consts::FRAC_PI_2,
                9 => std::f32::consts::PI,
                10 => std::f32::consts::E,
                11 => std::f32::consts::LOG2_E,
                12 => std::f32::consts::LOG10_E,
                13 => std::f32::consts::LN_2,
                14 => std::f32::consts::LN_10,
                15 => std::f32::consts::TAU,
                16 => std::f32::consts::FRAC_PI_6,
                17 => std::f32::consts::LOG2_10,
                18 => std::f32::consts::LOG10_2,
                19 => 1.0 / std::f32::consts::LN_2,
                _ => 0.0,
            };
            self.write_d(vd, size, [val; 4]);
            self.clear_prefixes();
        }
    }

    /// Ejecuta `VFPU5` (opcode `0x37`): `vpfxs`, `vpfxt`, `vpfxd`, `viim`, `vfim`.
    pub fn exec_vfpu5(&mut self, instr: u32) {
        let op = (instr >> 24) & 3;
        match op {
            0 | 1 => {
                // vpfxs / vpfxt
                let mut pfx = VfpuSrcPrefix::default();
                for i in 0..4 {
                    pfx.swizzle[i] = ((instr >> (i * 2)) & 3) as u8;
                    pfx.abs[i] = ((instr >> (8 + i)) & 1) != 0;
                    pfx.is_const[i] = ((instr >> (12 + i)) & 1) != 0;
                    pfx.neg[i] = ((instr >> (16 + i)) & 1) != 0;
                }
                if op == 0 {
                    self.pfx_s = pfx;
                    self.pfx_s_enabled = true;
                } else {
                    self.pfx_t = pfx;
                    self.pfx_t_enabled = true;
                }
            }
            2 => {
                // vpfxd
                let mut pfx = VfpuDestPrefix::default();
                for i in 0..4 {
                    pfx.sat[i] = ((instr >> (i * 2)) & 3) as u8;
                    pfx.mask[i] = ((instr >> (8 + i)) & 1) != 0;
                }
                self.pfx_d = pfx;
                self.pfx_d_enabled = true;
            }
            3 => {
                let vt = (instr >> 16) & 0x7F;
                let imm16 = (instr & 0xFFFF) as i16;
                let is_vfim = (instr & (1 << 23)) != 0;
                let val = if is_vfim {
                    half_to_f32(imm16 as u16)
                } else {
                    imm16 as f32
                };
                self.write_d(vt, 1, [val, 0.0, 0.0, 0.0]);
                self.clear_prefixes();
            }
            _ => {}
        }
    }

    /// Ejecuta `VFPU6` (opcode `0x3C`): matrices (`vmmul`, `vtfm2/3/4`, `vhtfm2/3/4`, `vmscl`, `vmidt`, `vmzero`, `vmone`, `vmmov`, `vqmul`, `vcross`).
    pub fn exec_vfpu6(&mut self, instr: u32) {
        let op = (instr >> 23) & 7;
        let size = Self::vector_size(instr);
        let vs = (instr >> 8) & 0x7F;
        let vt = (instr >> 16) & 0x7F;
        let vd = instr & 0x7F;

        match op {
            0 => {
                // vmmul: D = S * T (matrices size x size)
                let s_mtx = Self::resolve_matrix_indices(vs, size);
                let t_mtx = Self::resolve_matrix_indices(vt, size);
                let d_mtx = Self::resolve_matrix_indices(vd, size);
                let mut out = [[0.0f32; 4]; 4];
                for c in 0..size {
                    for r in 0..size {
                        let mut sum = 0.0f32;
                        for k in 0..size {
                            sum += self.regs[s_mtx[k][r]] * self.regs[t_mtx[c][k]];
                        }
                        out[c][r] = sum;
                    }
                }
                for c in 0..size {
                    for r in 0..size {
                        self.regs[d_mtx[c][r]] = out[c][r];
                    }
                }
            }
            1 | 2 => {
                // vtfm / vhtfm: D = S * T (matriz * vector)
                let hom = op == 1;
                let s_mtx = Self::resolve_matrix_indices(vs, size);
                let t_vec = self.read_t(vt, size);
                let mut d = [0.0f32; 4];
                for r in 0..size {
                    let mut sum = 0.0f32;
                    for k in 0..size {
                        let tk = if hom && k + 1 == size { 1.0 } else { t_vec[k] };
                        sum += self.regs[s_mtx[k][r]] * tk;
                    }
                    d[r] = sum;
                }
                self.write_d(vd, size, d);
            }
            4 => {
                // vmscl: escalar matriz
                let s_mtx = Self::resolve_matrix_indices(vs, size);
                let d_mtx = Self::resolve_matrix_indices(vd, size);
                let scale = self.read_t(vt, 1)[0];
                let mut out = [[0.0f32; 4]; 4];
                for c in 0..size {
                    for r in 0..size {
                        out[c][r] = self.regs[s_mtx[c][r]] * scale;
                    }
                }
                for c in 0..size {
                    for r in 0..size {
                        self.regs[d_mtx[c][r]] = out[c][r];
                    }
                }
            }
            5 => {
                // vqmul.q: multiplicación de cuaterniones
                let s = self.read_s(vs, 4);
                let t = self.read_t(vt, 4);
                let q = [
                    s[3] * t[0] + s[0] * t[3] + s[1] * t[2] - s[2] * t[1],
                    s[3] * t[1] - s[0] * t[2] + s[1] * t[3] + s[2] * t[0],
                    s[3] * t[2] + s[0] * t[1] - s[1] * t[0] + s[2] * t[3],
                    s[3] * t[3] - s[0] * t[0] - s[1] * t[1] - s[2] * t[2],
                ];
                self.write_d(vd, 4, q);
            }
            7 => {
                // Operaciones matriciales unarias según bits 16..20
                let sub = (instr >> 16) & 0x1F;
                let d_mtx = Self::resolve_matrix_indices(vd, size);
                match sub {
                    0x00 => {
                        // vmmov
                        let s_mtx = Self::resolve_matrix_indices(vs, size);
                        let mut tmp = [[0.0f32; 4]; 4];
                        for c in 0..size {
                            for r in 0..size {
                                tmp[c][r] = self.regs[s_mtx[c][r]];
                            }
                        }
                        for c in 0..size {
                            for r in 0..size {
                                self.regs[d_mtx[c][r]] = tmp[c][r];
                            }
                        }
                    }
                    0x03 => {
                        // vmidt
                        for c in 0..size {
                            for r in 0..size {
                                self.regs[d_mtx[c][r]] = if c == r { 1.0 } else { 0.0 };
                            }
                        }
                    }
                    0x06 => {
                        // vmzero
                        for c in 0..size {
                            for r in 0..size {
                                self.regs[d_mtx[c][r]] = 0.0;
                            }
                        }
                    }
                    0x07 => {
                        // vmone
                        for c in 0..size {
                            for r in 0..size {
                                self.regs[d_mtx[c][r]] = 1.0;
                            }
                        }
                    }
                    _ => {
                        // vcross.t
                        if (instr >> 20) & 7 == 0x05 && size == 3 {
                            let s = self.read_s(vs, 3);
                            let t = self.read_t(vt, 3);
                            let d = [
                                s[1] * t[2] - s[2] * t[1],
                                s[2] * t[0] - s[0] * t[2],
                                s[0] * t[1] - s[1] * t[0],
                                0.0,
                            ];
                            self.write_d(vd, 3, d);
                        }
                    }
                }
            }
            _ => {}
        }
        self.clear_prefixes();
    }

    fn resolve_matrix_indices(reg: u32, size: usize) -> [[usize; 4]; 4] {
        let mut out = [[0usize; 4]; 4];
        let mtx = ((reg >> 2) & 7) as usize;
        let transpose = (reg & 0x20) != 0;
        let row_off = if (reg & 0x40) != 0 && size == 2 { 2 } else { 0 };
        let col_off = (reg & 3) as usize;

        for c in 0..size {
            for r in 0..size {
                let (mc, mr) = if transpose {
                    ((row_off + r) & 3, (col_off + c) & 3)
                } else {
                    ((col_off + c) & 3, (row_off + r) & 3)
                };
                out[c][r] = Self::reg_index(mtx, mc, mr);
            }
        }
        out
    }
}

/// Convierte float16 IEEE 754 (usado por `vfim`) a `f32`.
fn half_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) as u32) << 31;
    let exp = ((h >> 10) & 0x1F) as u32;
    let mant = (h & 0x03FF) as u32;

    let bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e = 127 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x03FF) << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (mant << 13)
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::USER_MEMORY_BASE;

    #[test]
    fn performs_4x4_matrix_multiply_and_vector_transform() {
        let mut vfpu = VfpuState::new();
        // vmidt.q M000 (mtx 0 = identidad) -> opcode 0x3C, op=7, size=4 (b15=1,b7=1), sub=3, vd=0
        let vmidt_m0 = (0x3C << 26) | (7 << 23) | (3 << 16) | (1 << 15) | (1 << 7);
        vfpu.exec_vfpu6(vmidt_m0);

        // Escribir vector C100.q = [2, 3, 4, 1] (mtx 1 = reg 4)
        let mut mem = MemoryBus::new();
        mem.write_u32(USER_MEMORY_BASE, 2.0f32.to_bits());
        mem.write_u32(USER_MEMORY_BASE + 4, 3.0f32.to_bits());
        mem.write_u32(USER_MEMORY_BASE + 8, 4.0f32.to_bits());
        mem.write_u32(USER_MEMORY_BASE + 12, 1.0f32.to_bits());
        vfpu.lv_q(4, USER_MEMORY_BASE, &mem);

        // vtfm4.q C200.q (8), M000 (0), C100.q (4)
        let vtfm4 = (0x3C << 26) | (2 << 23) | (4 << 16) | (1 << 15) | (0 << 8) | (1 << 7) | 8;
        vfpu.exec_vfpu6(vtfm4);

        vfpu.sv_q(8, USER_MEMORY_BASE + 64, &mut mem);
        assert_eq!(f32::from_bits(mem.read_u32(USER_MEMORY_BASE + 64)), 2.0);
        assert_eq!(f32::from_bits(mem.read_u32(USER_MEMORY_BASE + 68)), 3.0);
        assert_eq!(f32::from_bits(mem.read_u32(USER_MEMORY_BASE + 72)), 4.0);
        assert_eq!(f32::from_bits(mem.read_u32(USER_MEMORY_BASE + 76)), 1.0);
    }

    #[test]
    fn computes_vdot_and_vcmp_flags() {
        let mut vfpu = VfpuState::new();
        // C000.t = [1, 2, 3], C010.t (reg 0x20? no, col 1 = idx 1 -> reg 1!)
        vfpu.regs[VfpuState::reg_index(0, 0, 0)] = 1.0;
        vfpu.regs[VfpuState::reg_index(0, 0, 1)] = 2.0;
        vfpu.regs[VfpuState::reg_index(0, 0, 2)] = 3.0;

        vfpu.regs[VfpuState::reg_index(0, 1, 0)] = 4.0;
        vfpu.regs[VfpuState::reg_index(0, 1, 1)] = 5.0;
        vfpu.regs[VfpuState::reg_index(0, 1, 2)] = 6.0;

        // vdot.t S100 (reg 4), C000.t (reg 0), C010.t (reg 1) -> size=3 (b15=1,b7=0)
        let vdot = (0x19 << 26) | (1 << 23) | (1 << 16) | (1 << 15) | (0 << 8) | 4;
        vfpu.exec_vfpu1(vdot);
        assert_eq!(vfpu.regs[VfpuState::reg_index(1, 0, 0)], 32.0);

        // vcmp.t LT (cond=2), C000.t (0), C010.t (1)
        let vcmp = (0x1B << 26) | (1 << 16) | (1 << 15) | 2;
        vfpu.exec_vfpu3(vcmp);
        assert!(vfpu.cc[5]); // todas las componentes <
    }
}
