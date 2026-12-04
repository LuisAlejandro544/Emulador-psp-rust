//! Intérprete MIPS32r2 little-endian de alto rendimiento (reloj objetivo 333 MHz) con:
//! - Caché directa de instrucciones pre-decodificadas (`65536` slots) coherente vía `code_generation`
//! - Branch Delay Slots reales (incluidos Branch Likely `BEQL`/`BNEL`/`BLEZL`/`BGTZL` y `BVFL`/`BVTL`)
//! - Coprocesador FPU (COP1) y unidad vectorial VFPU (COP2)
//! - Despacho de `SYSCALL` para el subsistema HLE.

use std::time::Instant;
use serde::Serialize;

use crate::memory::{MemoryBus, USER_MEMORY_BASE};
use crate::vfpu::VfpuState;

pub const TARGET_CPU_CLOCK_HZ: u64 = 333_000_000;
pub const CYCLES_PER_FRAME_333MHZ: u64 = TARGET_CPU_CLOCK_HZ / 60; // 5,550,000 ciclos/frame

const DECODE_CACHE_BITS: usize = 16;
const DECODE_CACHE_SIZE: usize = 1 << DECODE_CACHE_BITS;
const DECODE_CACHE_MASK: usize = DECODE_CACHE_SIZE - 1;

/// Resultado de ejecutar un ciclo de CPU en modo conectado al despachador HLE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuStepOutcome {
    Continue,
    Syscall(u32),
    Halted,
}

#[derive(Debug, Clone, Copy)]
enum FastOp {
    Nop,
    Addiu,
    Addu,
    Subu,
    And,
    Or,
    Xor,
    Lui,
    Ori,
    Andi,
    Xori,
    Sll,
    Srl,
    Sra,
    Slt,
    Sltu,
    Slti,
    Sltiu,
    Lw,
    Sw,
    Lbu,
    Lhu,
    Sb,
    Sh,
    Beq,
    Bne,
    J,
    Jal,
    Jr,
    Syscall,
    Raw(u32),
}

#[derive(Debug, Clone, Copy)]
struct DecodedSlot {
    pc_tag: u32,
    gen_tag: u32,
    op: FastOp,
    rs: u8,
    rt: u8,
    rd: u8,
    shamt: u8,
    imm: i32,
}

impl Default for DecodedSlot {
    fn default() -> Self {
        Self {
            pc_tag: u32::MAX,
            gen_tag: 0,
            op: FastOp::Nop,
            rs: 0,
            rt: 0,
            rd: 0,
            shamt: 0,
            imm: 0,
        }
    }
}

/// Estado arquitectónico completo del procesador MIPS32r2 + FPU + VFPU (COP2).
#[derive(Debug, Clone)]
pub struct CpuCore {
    pub regs: [u32; 32],
    pub fpu: [f32; 32],
    pub fpu_cc: bool,
    pub fcr31: u32,
    pub vfpu: VfpuState,
    pub pc: u32,
    pub hi: u32,
    pub lo: u32,
    pub cycles: u64,
    pub virtual_cycles: u64,
    pub clock_mhz: u32,
    pub halted: bool,
    /// Dirección destino pendiente tras ejecutar la instrucción en el delay slot.
    pending_branch: Option<u32>,
    pub memory: MemoryBus,
    decode_cache: Vec<DecodedSlot>,
}

/// Reporte de diagnóstico ejecutado directamente en Rust y serializado a Kotlin.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuDiagnosticReport {
    pub passed: bool,
    pub cycles_executed: u64,
    pub elapsed_micros: u64,
    pub result_v0: u32,
    pub final_pc: String,
    pub mips_estimate: f64,
    pub summary: String,
}

impl Default for CpuCore {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuCore {
    pub fn new() -> Self {
        let mut regs = [0u32; 32];
        regs[29] = 0x09FF_F000;
        Self {
            regs,
            fpu: [0.0; 32],
            fpu_cc: false,
            fcr31: 0,
            vfpu: VfpuState::new(),
            pc: USER_MEMORY_BASE,
            hi: 0,
            lo: 0,
            cycles: 0,
            virtual_cycles: 0,
            clock_mhz: 333,
            halted: false,
            pending_branch: None,
            memory: MemoryBus::new(),
            decode_cache: vec![DecodedSlot::default(); DECODE_CACHE_SIZE],
        }
    }

    pub fn reset(&mut self, entry_pc: u32) {
        self.regs.fill(0);
        self.regs[29] = 0x09FF_F000;
        self.fpu.fill(0.0);
        self.fpu_cc = false;
        self.fcr31 = 0;
        self.vfpu.reset();
        self.pc = entry_pc;
        self.hi = 0;
        self.lo = 0;
        self.cycles = 0;
        self.virtual_cycles = 0;
        self.clock_mhz = 333;
        self.halted = false;
        self.pending_branch = None;
        self.memory.invalidate_code_cache();
    }

    pub fn load_program(&mut self, base_addr: u32, words: &[u32]) {
        self.pc = base_addr;
        self.halted = false;
        self.pending_branch = None;
        for (i, word) in words.iter().enumerate() {
            let addr = base_addr.wrapping_add((i * 4) as u32);
            self.memory.write_u32(addr, *word);
        }
        self.memory.invalidate_code_cache();
    }

    #[inline(always)]
    pub fn set_reg(&mut self, idx: usize, val: u32) {
        if idx != 0 {
            self.regs[idx] = val;
        }
    }

    #[inline(always)]
    fn schedule_branch(&mut self, target: u32) {
        self.pending_branch = Some(target);
    }

    #[inline]
    pub fn clear_pending_branch(&mut self) {
        self.pending_branch = None;
    }

    #[inline]
    pub fn invalidate_icache(&mut self) {
        self.memory.invalidate_code_cache();
    }

    /// Adelanta el reloj virtual (333 MHz) cuando el hilo cede en `WaitVblankStart` / `DelayThread`.
    #[inline]
    pub fn advance_idle_cycles(&mut self, cycles_to_skip: u64) {
        self.virtual_cycles = self.virtual_cycles.wrapping_add(cycles_to_skip);
    }

    /// Devuelve el presupuesto de ciclos por frame (1/60s) según la frecuencia configurada (222/333 MHz).
    #[inline]
    pub fn frame_cycle_budget(&self) -> u64 {
        (self.clock_mhz.clamp(66, 333) as u64) * 1_000_000 / 60
    }

    /// Ejecuta una instrucción simple (usado por diagnósticos y pruebas unitarias sin HLE,
    /// deteniendo la CPU cuando encuentra `SYSCALL`).
    pub fn step(&mut self) {
        if let CpuStepOutcome::Syscall(_) = self.step_with_syscall() {
            self.halted = true;
        }
    }

    #[inline]
    fn decode_slot(pc: u32, gen_tag: u32, instr: u32) -> DecodedSlot {
        let opcode = instr >> 26;
        let rs = ((instr >> 21) & 0x1F) as u8;
        let rt = ((instr >> 16) & 0x1F) as u8;
        let rd = ((instr >> 11) & 0x1F) as u8;
        let shamt = ((instr >> 6) & 0x1F) as u8;
        let funct = instr & 0x3F;
        let imm_u = instr & 0xFFFF;
        let imm_s = (imm_u as i16) as i32;

        let (op, imm) = if instr == 0 {
            (FastOp::Nop, 0)
        } else {
            match opcode {
                0x00 => match funct {
                    0x00 if rs == 0 => (FastOp::Sll, 0),
                    0x02 if rs == 0 => (FastOp::Srl, 0),
                    0x03 if rs == 0 => (FastOp::Sra, 0),
                    0x08 => (FastOp::Jr, 0),
                    0x0C => (FastOp::Syscall, ((instr >> 6) & 0x000F_FFFF) as i32),
                    0x20 | 0x21 => (FastOp::Addu, 0),
                    0x22 | 0x23 => (FastOp::Subu, 0),
                    0x24 => (FastOp::And, 0),
                    0x25 => (FastOp::Or, 0),
                    0x26 => (FastOp::Xor, 0),
                    0x2A => (FastOp::Slt, 0),
                    0x2B => (FastOp::Sltu, 0),
                    _ => (FastOp::Raw(instr), 0),
                },
                0x02 => (FastOp::J, ((instr & 0x03FF_FFFF) << 2) as i32),
                0x03 => (FastOp::Jal, ((instr & 0x03FF_FFFF) << 2) as i32),
                0x04 => (FastOp::Beq, imm_s << 2),
                0x05 => (FastOp::Bne, imm_s << 2),
                0x08 | 0x09 => (FastOp::Addiu, imm_s),
                0x0A => (FastOp::Slti, imm_s),
                0x0B => (FastOp::Sltiu, imm_s),
                0x0C => (FastOp::Andi, imm_u as i32),
                0x0D => (FastOp::Ori, imm_u as i32),
                0x0E => (FastOp::Xori, imm_u as i32),
                0x0F => (FastOp::Lui, (imm_u << 16) as i32),
                0x23 => (FastOp::Lw, imm_s),
                0x24 => (FastOp::Lbu, imm_s),
                0x25 => (FastOp::Lhu, imm_s),
                0x28 => (FastOp::Sb, imm_s),
                0x29 => (FastOp::Sh, imm_s),
                0x2B => (FastOp::Sw, imm_s),
                _ => (FastOp::Raw(instr), 0),
            }
        };

        DecodedSlot {
            pc_tag: pc,
            gen_tag,
            op,
            rs,
            rt,
            rd,
            shamt,
            imm,
        }
    }

    /// Ejecuta un ciclo MIPS32r2 + FPU + VFPU usando caché directa de instrucciones pre-decodificadas.
    #[inline]
    pub fn step_with_syscall(&mut self) -> CpuStepOutcome {
        if self.halted {
            return CpuStepOutcome::Halted;
        }

        let current_pc = self.pc;
        let gen32 = self.memory.code_generation as u32;
        let cache_idx = ((current_pc >> 2) as usize) & DECODE_CACHE_MASK;
        let cached = self.decode_cache[cache_idx];
        let slot = if cached.pc_tag == current_pc && cached.gen_tag == gen32 {
            cached
        } else {
            let instr = self.memory.read_u32(current_pc);
            let decoded = Self::decode_slot(current_pc, gen32, instr);
            self.decode_cache[cache_idx] = decoded;
            decoded
        };

        let taken_branch_target = self.pending_branch.take();
        let sequential_next = current_pc.wrapping_add(4);
        self.pc = sequential_next;
        self.cycles += 1;
        self.virtual_cycles += 1;

        let mut syscall_code: Option<u32> = None;
        let rs = slot.rs as usize;
        let rt = slot.rt as usize;
        let rd = slot.rd as usize;

        match slot.op {
            FastOp::Nop => {}
            FastOp::Addiu => self.set_reg(rt, self.regs[rs].wrapping_add(slot.imm as u32)),
            FastOp::Addu => self.set_reg(rd, self.regs[rs].wrapping_add(self.regs[rt])),
            FastOp::Subu => self.set_reg(rd, self.regs[rs].wrapping_sub(self.regs[rt])),
            FastOp::And => self.set_reg(rd, self.regs[rs] & self.regs[rt]),
            FastOp::Or => self.set_reg(rd, self.regs[rs] | self.regs[rt]),
            FastOp::Xor => self.set_reg(rd, self.regs[rs] ^ self.regs[rt]),
            FastOp::Lui => self.set_reg(rt, slot.imm as u32),
            FastOp::Ori => self.set_reg(rt, self.regs[rs] | (slot.imm as u32)),
            FastOp::Andi => self.set_reg(rt, self.regs[rs] & (slot.imm as u32)),
            FastOp::Xori => self.set_reg(rt, self.regs[rs] ^ (slot.imm as u32)),
            FastOp::Sll => self.set_reg(rd, self.regs[rt].wrapping_shl(slot.shamt as u32)),
            FastOp::Srl => self.set_reg(rd, self.regs[rt].wrapping_shr(slot.shamt as u32)),
            FastOp::Sra => self.set_reg(rd, ((self.regs[rt] as i32).wrapping_shr(slot.shamt as u32)) as u32),
            FastOp::Slt => self.set_reg(rd, u32::from((self.regs[rs] as i32) < (self.regs[rt] as i32))),
            FastOp::Sltu => self.set_reg(rd, u32::from(self.regs[rs] < self.regs[rt])),
            FastOp::Slti => self.set_reg(rt, u32::from((self.regs[rs] as i32) < slot.imm)),
            FastOp::Sltiu => self.set_reg(rt, u32::from(self.regs[rs] < (slot.imm as u32))),
            FastOp::Lw => {
                let addr = self.regs[rs].wrapping_add(slot.imm as u32);
                self.set_reg(rt, self.memory.read_u32(addr));
            }
            FastOp::Sw => {
                let addr = self.regs[rs].wrapping_add(slot.imm as u32);
                self.memory.write_u32(addr, self.regs[rt]);
            }
            FastOp::Lbu => {
                let addr = self.regs[rs].wrapping_add(slot.imm as u32);
                self.set_reg(rt, self.memory.read_u8(addr) as u32);
            }
            FastOp::Lhu => {
                let addr = self.regs[rs].wrapping_add(slot.imm as u32);
                self.set_reg(rt, self.memory.read_u16(addr) as u32);
            }
            FastOp::Sb => {
                let addr = self.regs[rs].wrapping_add(slot.imm as u32);
                self.memory.write_u8(addr, self.regs[rt] as u8);
            }
            FastOp::Sh => {
                let addr = self.regs[rs].wrapping_add(slot.imm as u32);
                self.memory.write_u16(addr, self.regs[rt] as u16);
            }
            FastOp::Beq => {
                if self.regs[rs] == self.regs[rt] {
                    self.schedule_branch(sequential_next.wrapping_add(slot.imm as u32));
                }
            }
            FastOp::Bne => {
                if self.regs[rs] != self.regs[rt] {
                    self.schedule_branch(sequential_next.wrapping_add(slot.imm as u32));
                }
            }
            FastOp::J => {
                let target = (sequential_next & 0xF000_0000) | (slot.imm as u32);
                self.schedule_branch(target);
            }
            FastOp::Jal => {
                self.set_reg(31, sequential_next.wrapping_add(4));
                let target = (sequential_next & 0xF000_0000) | (slot.imm as u32);
                self.schedule_branch(target);
            }
            FastOp::Jr => self.schedule_branch(self.regs[rs]),
            FastOp::Syscall => syscall_code = Some(slot.imm as u32),
            FastOp::Raw(instr) => {
                syscall_code = self.exec_complex_instruction(instr, sequential_next, taken_branch_target.is_some());
            }
        }

        if let Some(target) = taken_branch_target {
            self.pc = target;
        }

        if self.halted {
            CpuStepOutcome::Halted
        } else if let Some(code) = syscall_code {
            CpuStepOutcome::Syscall(code)
        } else {
            CpuStepOutcome::Continue
        }
    }

    fn exec_complex_instruction(
        &mut self,
        instr: u32,
        sequential_next: u32,
        in_delay_slot: bool,
    ) -> Option<u32> {
        let opcode = instr >> 26;
        let rs = ((instr >> 21) & 0x1F) as usize;
        let rt = ((instr >> 16) & 0x1F) as usize;
        let rd = ((instr >> 11) & 0x1F) as usize;
        let shamt = (instr >> 6) & 0x1F;
        let funct = instr & 0x3F;
        let imm_u = instr & 0xFFFF;
        let imm_s = (imm_u as i16) as i32;

        match opcode {
            // SPECIAL
            0x00 => match funct {
                0x02 => self.set_reg(rd, self.regs[rt].rotate_right(shamt)), // ROTR
                0x04 => self.set_reg(rd, self.regs[rt].wrapping_shl(self.regs[rs] & 0x1F)), // SLLV
                0x06 => {
                    let shift = self.regs[rs] & 0x1F;
                    if shamt == 1 {
                        self.set_reg(rd, self.regs[rt].rotate_right(shift)); // ROTRV
                    } else {
                        self.set_reg(rd, self.regs[rt].wrapping_shr(shift)); // SRLV
                    }
                }
                0x07 => self.set_reg(rd, ((self.regs[rt] as i32).wrapping_shr(self.regs[rs] & 0x1F)) as u32),
                0x09 => {
                    let target = self.regs[rs];
                    self.set_reg(rd, sequential_next.wrapping_add(4));
                    self.schedule_branch(target);
                }
                0x0A => {
                    if self.regs[rt] == 0 {
                        self.set_reg(rd, self.regs[rs]);
                    }
                }
                0x0B => {
                    if self.regs[rt] != 0 {
                        self.set_reg(rd, self.regs[rs]);
                    }
                }
                0x0D => self.halted = true,
                0x10 => self.set_reg(rd, self.hi),
                0x11 => self.hi = self.regs[rs],
                0x12 => self.set_reg(rd, self.lo),
                0x13 => self.lo = self.regs[rs],
                0x18 => {
                    let prod = (self.regs[rs] as i32 as i64) * (self.regs[rt] as i32 as i64);
                    self.lo = prod as u32;
                    self.hi = (prod >> 32) as u32;
                }
                0x19 => {
                    let prod = (self.regs[rs] as u64) * (self.regs[rt] as u64);
                    self.lo = prod as u32;
                    self.hi = (prod >> 32) as u32;
                }
                0x1A => {
                    let denom = self.regs[rt] as i32;
                    if denom != 0 {
                        let num = self.regs[rs] as i32;
                        self.lo = num.wrapping_div(denom) as u32;
                        self.hi = num.wrapping_rem(denom) as u32;
                    }
                }
                0x1B => {
                    let denom = self.regs[rt];
                    if denom != 0 {
                        let num = self.regs[rs];
                        self.lo = num / denom;
                        self.hi = num % denom;
                    }
                }
                0x27 => self.set_reg(rd, !(self.regs[rs] | self.regs[rt])),
                0x2C => {
                    let a = self.regs[rs] as i32;
                    let b = self.regs[rt] as i32;
                    self.set_reg(rd, a.max(b) as u32);
                }
                0x2D => {
                    let a = self.regs[rs] as i32;
                    let b = self.regs[rt] as i32;
                    self.set_reg(rd, a.min(b) as u32);
                }
                _ => {}
            },
            // REGIMM
            0x01 => {
                let val = self.regs[rs] as i32;
                let branch_offset = sequential_next.wrapping_add((imm_s << 2) as u32);
                match rt {
                    0x00 if val < 0 => self.schedule_branch(branch_offset),
                    0x01 if val >= 0 => self.schedule_branch(branch_offset),
                    0x02 => {
                        if val < 0 {
                            self.schedule_branch(branch_offset);
                        } else if !in_delay_slot {
                            self.pc = sequential_next.wrapping_add(4);
                        }
                    }
                    0x03 => {
                        if val >= 0 {
                            self.schedule_branch(branch_offset);
                        } else if !in_delay_slot {
                            self.pc = sequential_next.wrapping_add(4);
                        }
                    }
                    0x10 => {
                        self.set_reg(31, sequential_next.wrapping_add(4));
                        if val < 0 {
                            self.schedule_branch(branch_offset);
                        }
                    }
                    0x11 => {
                        self.set_reg(31, sequential_next.wrapping_add(4));
                        if val >= 0 {
                            self.schedule_branch(branch_offset);
                        }
                    }
                    _ => {}
                }
            }
            0x06 => {
                if (self.regs[rs] as i32) <= 0 {
                    self.schedule_branch(sequential_next.wrapping_add((imm_s << 2) as u32));
                }
            }
            0x07 => {
                if (self.regs[rs] as i32) > 0 {
                    self.schedule_branch(sequential_next.wrapping_add((imm_s << 2) as u32));
                }
            }
            0x11 => self.exec_cop1(instr, rs, rt, rd, shamt, funct, imm_s, sequential_next, in_delay_slot),
            // COP2 (VFPU MFV/MTV/MFVC/MTVC/BVF/BVT)
            0x12 => self.exec_cop2(instr, rs, rt, imm_s, sequential_next, in_delay_slot),
            // Branch Likely
            0x14 => {
                if self.regs[rs] == self.regs[rt] {
                    self.schedule_branch(sequential_next.wrapping_add((imm_s << 2) as u32));
                } else if !in_delay_slot {
                    self.pc = sequential_next.wrapping_add(4);
                }
            }
            0x15 => {
                if self.regs[rs] != self.regs[rt] {
                    self.schedule_branch(sequential_next.wrapping_add((imm_s << 2) as u32));
                } else if !in_delay_slot {
                    self.pc = sequential_next.wrapping_add(4);
                }
            }
            0x16 => {
                if (self.regs[rs] as i32) <= 0 {
                    self.schedule_branch(sequential_next.wrapping_add((imm_s << 2) as u32));
                } else if !in_delay_slot {
                    self.pc = sequential_next.wrapping_add(4);
                }
            }
            0x17 => {
                if (self.regs[rs] as i32) > 0 {
                    self.schedule_branch(sequential_next.wrapping_add((imm_s << 2) as u32));
                } else if !in_delay_slot {
                    self.pc = sequential_next.wrapping_add(4);
                }
            }
            // VFPU0 / VFPU1 / VFPU3
            0x18 => self.vfpu.exec_vfpu0(instr),
            0x19 => self.vfpu.exec_vfpu1(instr),
            0x1B => self.vfpu.exec_vfpu3(instr),
            // SPECIAL2
            0x1C => match funct {
                0x00 => {
                    let acc = ((self.hi as i64) << 32) | (self.lo as u64 as i64);
                    let prod = (self.regs[rs] as i32 as i64) * (self.regs[rt] as i32 as i64);
                    let res = acc.wrapping_add(prod);
                    self.lo = res as u32;
                    self.hi = (res >> 32) as u32;
                }
                0x01 => {
                    let acc = ((self.hi as u64) << 32) | (self.lo as u64);
                    let prod = (self.regs[rs] as u64) * (self.regs[rt] as u64);
                    let res = acc.wrapping_add(prod);
                    self.lo = res as u32;
                    self.hi = (res >> 32) as u32;
                }
                0x02 => {
                    let prod = (self.regs[rs] as i32).wrapping_mul(self.regs[rt] as i32);
                    self.set_reg(rd, prod as u32);
                }
                0x04 => {
                    let acc = ((self.hi as i64) << 32) | (self.lo as u64 as i64);
                    let prod = (self.regs[rs] as i32 as i64) * (self.regs[rt] as i32 as i64);
                    let res = acc.wrapping_sub(prod);
                    self.lo = res as u32;
                    self.hi = (res >> 32) as u32;
                }
                0x05 => {
                    let acc = ((self.hi as u64) << 32) | (self.lo as u64);
                    let prod = (self.regs[rs] as u64) * (self.regs[rt] as u64);
                    let res = acc.wrapping_sub(prod);
                    self.lo = res as u32;
                    self.hi = (res >> 32) as u32;
                }
                0x20 => self.set_reg(rd, self.regs[rs].leading_zeros()),
                0x21 => self.set_reg(rd, self.regs[rs].leading_ones()),
                _ => {}
            },
            // SPECIAL3
            0x1F => match funct {
                0x00 => {
                    let pos = shamt;
                    let size = rd + 1;
                    let mask = if size >= 32 { u32::MAX } else { (1u32 << size) - 1 };
                    self.set_reg(rt, (self.regs[rs] >> pos) & mask);
                }
                0x04 => {
                    let lsb = shamt;
                    let msb = rd as u32;
                    if msb >= lsb {
                        let size = msb - lsb + 1;
                        let mask = if size >= 32 { u32::MAX } else { (1u32 << size) - 1 };
                        let shifted_mask = mask << lsb;
                        let inserted = (self.regs[rs] & mask) << lsb;
                        self.set_reg(rt, (self.regs[rt] & !shifted_mask) | inserted);
                    }
                }
                0x20 => match shamt {
                    0x02 => {
                        let v = self.regs[rt];
                        let lo = (v as u16).swap_bytes() as u32;
                        let hi = ((v >> 16) as u16).swap_bytes() as u32;
                        self.set_reg(rd, (hi << 16) | lo);
                    }
                    0x10 => self.set_reg(rd, (self.regs[rt] as i8) as i32 as u32),
                    0x18 => self.set_reg(rd, (self.regs[rt] as i16) as i32 as u32),
                    _ => {}
                },
                _ => {}
            },
            0x20 => {
                let addr = self.regs[rs].wrapping_add(imm_s as u32);
                self.set_reg(rt, (self.memory.read_u8(addr) as i8) as i32 as u32);
            }
            0x21 => {
                let addr = self.regs[rs].wrapping_add(imm_s as u32);
                self.set_reg(rt, (self.memory.read_u16(addr) as i16) as i32 as u32);
            }
            0x22 => {
                let addr = self.regs[rs].wrapping_add(imm_s as u32);
                let aligned = self.memory.read_u32(addr & !3);
                let shift = (3 - (addr & 3)) * 8;
                let mask = 0xFFFF_FFFFu32 << shift;
                self.set_reg(rt, (self.regs[rt] & !mask) | (aligned << shift));
            }
            0x26 => {
                let addr = self.regs[rs].wrapping_add(imm_s as u32);
                let aligned = self.memory.read_u32(addr & !3);
                let shift = (addr & 3) * 8;
                let mask = 0xFFFF_FFFFu32 >> shift;
                self.set_reg(rt, (self.regs[rt] & !mask) | (aligned >> shift));
            }
            0x2A => {
                let addr = self.regs[rs].wrapping_add(imm_s as u32);
                let base_addr = addr & !3;
                let existing = self.memory.read_u32(base_addr);
                let shift = (3 - (addr & 3)) * 8;
                let mask = 0xFFFF_FFFFu32 >> shift;
                self.memory.write_u32(base_addr, (existing & !mask) | (self.regs[rt] >> shift));
            }
            0x2E => {
                let addr = self.regs[rs].wrapping_add(imm_s as u32);
                let base_addr = addr & !3;
                let existing = self.memory.read_u32(base_addr);
                let shift = (addr & 3) * 8;
                let mask = 0xFFFF_FFFFu32 << shift;
                self.memory.write_u32(base_addr, (existing & !mask) | (self.regs[rt] << shift));
            }
            0x31 => {
                let addr = self.regs[rs].wrapping_add(imm_s as u32);
                self.fpu[rt] = f32::from_bits(self.memory.read_u32(addr));
            }
            // LWC2 (lv.s)
            0x32 => {
                let vt = ((instr >> 16) & 0x1F) | ((instr & 0x03) << 5);
                let off = ((instr & 0xFFFC) as i16) as i32;
                let addr = self.regs[rs].wrapping_add(off as u32);
                self.vfpu.lv_s(vt, addr, &self.memory);
            }
            // VFPU4
            0x34 => self.vfpu.exec_vfpu4(instr),
            // LVL.Q / LVR.Q
            0x35 => {
                let vt = ((instr >> 16) & 0x1F) | ((instr & 0x01) << 5);
                let off = ((instr & 0xFFFC) as i16) as i32;
                let addr = self.regs[rs].wrapping_add(off as u32);
                if (instr & 0x02) == 0 {
                    self.vfpu.lvl_q(vt, addr, &self.memory);
                } else {
                    self.vfpu.lvr_q(vt, addr, &self.memory);
                }
            }
            // LDC2 (lv.q)
            0x36 => {
                let vt = ((instr >> 16) & 0x1F) | ((instr & 0x03) << 5);
                let off = ((instr & 0xFFFC) as i16) as i32;
                let addr = self.regs[rs].wrapping_add(off as u32);
                self.vfpu.lv_q(vt, addr, &self.memory);
            }
            // VFPU5 (prefijos)
            0x37 => self.vfpu.exec_vfpu5(instr),
            0x39 => {
                let addr = self.regs[rs].wrapping_add(imm_s as u32);
                self.memory.write_u32(addr, self.fpu[rt].to_bits());
            }
            // SWC2 (sv.s)
            0x3A => {
                let vt = ((instr >> 16) & 0x1F) | ((instr & 0x03) << 5);
                let off = ((instr & 0xFFFC) as i16) as i32;
                let addr = self.regs[rs].wrapping_add(off as u32);
                self.vfpu.sv_s(vt, addr, &mut self.memory);
            }
            // VFPU6 (matrices)
            0x3C => self.vfpu.exec_vfpu6(instr),
            // SVL.Q / SVR.Q
            0x3D => {
                let vt = ((instr >> 16) & 0x1F) | ((instr & 0x01) << 5);
                let off = ((instr & 0xFFFC) as i16) as i32;
                let addr = self.regs[rs].wrapping_add(off as u32);
                if (instr & 0x02) == 0 {
                    self.vfpu.svl_q(vt, addr, &mut self.memory);
                } else {
                    self.vfpu.svr_q(vt, addr, &mut self.memory);
                }
            }
            // SDC2 (sv.q)
            0x3E => {
                let vt = ((instr >> 16) & 0x1F) | ((instr & 0x03) << 5);
                let off = ((instr & 0xFFFC) as i16) as i32;
                let addr = self.regs[rs].wrapping_add(off as u32);
                self.vfpu.sv_q(vt, addr, &mut self.memory);
            }
            _ => {}
        }

        None
    }

    fn exec_cop2(
        &mut self,
        instr: u32,
        rs: usize,
        rt: usize,
        imm_s: i32,
        sequential_next: u32,
        in_delay_slot: bool,
    ) {
        match rs {
            0x03 => {
                let reg = instr & 0xFF;
                if reg < 128 {
                    let idx = VfpuState::resolve_vec_indices(reg, 1)[0];
                    self.set_reg(rt, self.vfpu.regs[idx].to_bits());
                } else {
                    self.set_reg(rt, self.vfpu.read_control(reg));
                }
            }
            0x07 => {
                let reg = instr & 0xFF;
                if reg < 128 {
                    let idx = VfpuState::resolve_vec_indices(reg, 1)[0];
                    self.vfpu.regs[idx] = f32::from_bits(self.regs[rt]);
                } else {
                    self.vfpu.write_control(reg, self.regs[rt]);
                }
            }
            0x08 => {
                let cc_idx = ((instr >> 18) & 7) as usize;
                let expect_true = ((instr >> 16) & 1) != 0;
                let likely = ((instr >> 17) & 1) != 0;
                let cc_val = if cc_idx < 6 { self.vfpu.cc[cc_idx] } else { false };
                if cc_val == expect_true {
                    self.schedule_branch(sequential_next.wrapping_add((imm_s << 2) as u32));
                } else if likely && !in_delay_slot {
                    self.pc = sequential_next.wrapping_add(4);
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_cop1(
        &mut self,
        instr: u32,
        rs: usize,
        rt: usize,
        rd: usize,
        shamt: u32,
        funct: u32,
        imm_s: i32,
        sequential_next: u32,
        in_delay_slot: bool,
    ) {
        let fd = shamt as usize;
        let fs = rd;
        let ft = rt;

        match rs {
            0x00 => self.set_reg(rt, self.fpu[fs].to_bits()),
            0x02 => {
                let v = if fs == 31 { self.fcr31 } else { 0 };
                self.set_reg(rt, v);
            }
            0x04 => self.fpu[fs] = f32::from_bits(self.regs[rt]),
            0x06 => {
                if fs == 31 {
                    self.fcr31 = self.regs[rt];
                    self.fpu_cc = (self.fcr31 & (1 << 23)) != 0;
                }
            }
            0x08 => {
                let cond = match rt & 0x03 {
                    0 => !self.fpu_cc,
                    1 => self.fpu_cc,
                    2 => !self.fpu_cc,
                    _ => self.fpu_cc,
                };
                let likely = (rt & 0x02) != 0;
                if cond {
                    self.schedule_branch(sequential_next.wrapping_add((imm_s << 2) as u32));
                } else if likely && !in_delay_slot {
                    self.pc = sequential_next.wrapping_add(4);
                }
            }
            0x10 => match funct {
                0x00 => self.fpu[fd] = self.fpu[fs] + self.fpu[ft],
                0x01 => self.fpu[fd] = self.fpu[fs] - self.fpu[ft],
                0x02 => self.fpu[fd] = self.fpu[fs] * self.fpu[ft],
                0x03 => self.fpu[fd] = self.fpu[fs] / self.fpu[ft],
                0x04 => self.fpu[fd] = self.fpu[fs].sqrt(),
                0x05 => self.fpu[fd] = self.fpu[fs].abs(),
                0x06 => self.fpu[fd] = self.fpu[fs],
                0x07 => self.fpu[fd] = -self.fpu[fs],
                0x0C => self.fpu[fd] = f32::from_bits((self.fpu[fs].round() as i32) as u32),
                0x0D => self.fpu[fd] = f32::from_bits((self.fpu[fs].trunc() as i32) as u32),
                0x0E => self.fpu[fd] = f32::from_bits((self.fpu[fs].ceil() as i32) as u32),
                0x0F => self.fpu[fd] = f32::from_bits((self.fpu[fs].floor() as i32) as u32),
                0x24 => self.fpu[fd] = f32::from_bits((self.fpu[fs] as i32) as u32),
                0x30..=0x3F => {
                    let a = self.fpu[fs];
                    let b = self.fpu[ft];
                    let unordered = a.is_nan() || b.is_nan();
                    let eq = !unordered && a == b;
                    let lt = !unordered && a < b;
                    let cond_bits = instr & 0x0F;
                    self.fpu_cc = ((cond_bits & 1) != 0 && unordered)
                        || ((cond_bits & 2) != 0 && eq)
                        || ((cond_bits & 4) != 0 && lt);
                    if self.fpu_cc {
                        self.fcr31 |= 1 << 23;
                    } else {
                        self.fcr31 &= !(1 << 23);
                    }
                }
                _ => {}
            },
            0x14 => {
                if funct == 0x20 {
                    let i = self.fpu[fs].to_bits() as i32;
                    self.fpu[fd] = i as f32;
                }
            }
            _ => {}
        }
    }
}

/// Ejecuta un programa real de Fibonacci (N=12 -> 144) en MIPS32r2 dentro de Rust
/// usando delay slots reales (`NOP` tras los saltos) para validar el pipeline.
pub fn run_diagnostic_program() -> CpuDiagnosticReport {
    let mut cpu = CpuCore::new();
    let program: [u32; 13] = [
        0x2408_0000, // 0x00: addiu $t0, $zero, 0
        0x2409_0001, // 0x04: addiu $t1, $zero, 1
        0x240A_000C, // 0x08: addiu $t2, $zero, 12
        0x1140_0007, // 0x0C: beq   $t2, $zero, +7 -> 0x2C
        0x0000_0000, // 0x10: nop (delay slot)
        0x0109_5821, // 0x14: addu  $t3, $t0, $t1
        0x0120_4021, // 0x18: addu  $t0, $t1, $zero
        0x0160_4821, // 0x1C: addu  $t1, $t3, $zero
        0x254A_FFFF, // 0x20: addiu $t2, $t2, -1
        0x1540_FFF9, // 0x24: bne   $t2, $zero, -7 -> 0x0C
        0x0000_0000, // 0x28: nop (delay slot)
        0x0100_1021, // 0x2C: addu  $v0, $t0, $zero
        0x0000_000C, // 0x30: syscall (halt)
    ];

    cpu.load_program(USER_MEMORY_BASE, &program);
    let started = Instant::now();
    while !cpu.halted && cpu.cycles < 10_000 {
        cpu.step();
    }
    let elapsed_micros = started.elapsed().as_micros().max(1) as u64;
    let v0 = cpu.regs[2];
    let mips = (cpu.cycles as f64) / (elapsed_micros as f64);

    CpuDiagnosticReport {
        passed: cpu.halted && v0 == 144,
        cycles_executed: cpu.cycles,
        elapsed_micros,
        result_v0: v0,
        final_pc: format!("0x{:08X}", cpu.pc),
        mips_estimate: (mips * 100.0).round() / 100.0,
        summary: format!(
            "MIPS32r2 + Caché + VFPU en Rust: Fib(12)={} en {} ciclos ({} µs)",
            v0, cpu.cycles, elapsed_micros
        ),
    }
}

/// Ejecuta un benchmark de alto rendimiento con la caché pre-decodificada (objetivo 333 MHz).
pub fn run_step_benchmark(iterations: u32) -> CpuDiagnosticReport {
    let clamped = iterations.clamp(1_000, 5_550_000);
    let mut cpu = CpuCore::new();
    let jump_target = 0x0800_0000 | (((USER_MEMORY_BASE + 4) >> 2) & 0x03FF_FFFF);
    let program: [u32; 4] = [
        0x2408_0001, // addiu $t0, $zero, 1
        0x2508_0001, // addiu $t0, $t0, 1
        jump_target, // j     USER_MEMORY_BASE + 4
        0x0108_1021, // addu  $v0, $t0, $t0 (ejecutado en delay slot del salto!)
    ];

    cpu.load_program(USER_MEMORY_BASE, &program);
    let started = Instant::now();
    for _ in 0..clamped {
        cpu.step();
    }
    let elapsed_micros = started.elapsed().as_micros().max(1) as u64;
    let mips = (cpu.cycles as f64) / (elapsed_micros as f64);

    CpuDiagnosticReport {
        passed: cpu.cycles == clamped as u64,
        cycles_executed: cpu.cycles,
        elapsed_micros,
        result_v0: cpu.regs[2],
        final_pc: format!("0x{:08X}", cpu.pc),
        mips_estimate: (mips * 100.0).round() / 100.0,
        summary: format!(
            "Benchmark Caché 333MHz: {} ciclos en {} µs ({:.2} MIPS)",
            cpu.cycles, elapsed_micros, mips
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executes_delay_slot_before_taking_jump() {
        let mut cpu = CpuCore::new();
        let target = USER_MEMORY_BASE + 16;
        let j_instr = 0x0800_0000 | ((target >> 2) & 0x03FF_FFFF);

        let program: [u32; 6] = [
            j_instr,     // 0x00: j +16
            0x2408_002A, // 0x04: addiu $t0, $zero, 42 (delay slot -> DEBE ejecutarse)
            0x2408_0063, // 0x08: addiu $t0, $zero, 99 (saltado!)
            0x0000_0000, // 0x0C: nop
            0x2508_0001, // 0x10: addiu $t0, $t0, 1 -> 43
            0x0000_000C, // 0x14: syscall
        ];
        cpu.load_program(USER_MEMORY_BASE, &program);
        while !cpu.halted && cpu.cycles < 100 {
            cpu.step();
        }
        assert!(cpu.halted);
        assert_eq!(cpu.regs[8], 43);
    }

    #[test]
    fn handles_syscall_inside_jr_ra_delay_slot() {
        let mut cpu = CpuCore::new();
        let stub_addr = USER_MEMORY_BASE + 0x100;
        let ret_addr = USER_MEMORY_BASE + 8;

        let jal_instr = 0x0C00_0000 | ((stub_addr >> 2) & 0x03FF_FFFF);
        cpu.load_program(
            USER_MEMORY_BASE,
            &[jal_instr, 0x0000_0000, 0x2443_000A, 0x0000_000C],
        );

        cpu.memory.write_u32(stub_addr, 0x03E0_0008);
        cpu.memory.write_u32(stub_addr + 4, (5 << 6) | 0x0C);
        cpu.invalidate_icache();

        let mut saw_syscall_5 = false;
        for _ in 0..20 {
            match cpu.step_with_syscall() {
                CpuStepOutcome::Continue => {}
                CpuStepOutcome::Syscall(5) => {
                    saw_syscall_5 = true;
                    assert_eq!(cpu.pc, ret_addr);
                    cpu.set_reg(2, 32);
                }
                CpuStepOutcome::Syscall(0) | CpuStepOutcome::Halted => {
                    cpu.halted = true;
                    break;
                }
                CpuStepOutcome::Syscall(_) => {}
            }
        }
        assert!(saw_syscall_5);
        assert!(cpu.halted);
        assert_eq!(cpu.regs[3], 42);
    }

    #[test]
    fn executes_fpu_and_vfpu_cop2_instructions() {
        let mut cpu = CpuCore::new();
        // mtv $a0 -> S000 (reg 0), mtv $a1 -> S010 (reg 0x20), vadd.s S020 (0x40), S000, S010, mfv $v0 <- S020
        cpu.regs[4] = 3.5f32.to_bits();
        cpu.regs[5] = 4.25f32.to_bits();
        let mtv_s000 = (0x12 << 26) | (0x07 << 21) | (4 << 16) | 0x00;
        let mtv_s010 = (0x12 << 26) | (0x07 << 21) | (5 << 16) | 0x20;
        let vadd_s020 = (0x18 << 26) | (0x20 << 16) | (0x00 << 8) | 0x40;
        let mfv_s020 = (0x12 << 26) | (0x03 << 21) | (2 << 16) | 0x40;
        cpu.load_program(
            USER_MEMORY_BASE,
            &[mtv_s000, mtv_s010, vadd_s020, mfv_s020, 0x0000_000C],
        );
        while !cpu.halted && cpu.cycles < 20 {
            cpu.step();
        }
        assert_eq!(f32::from_bits(cpu.regs[2]), 7.75f32);
    }

    #[test]
    fn diagnostic_fibonacci_computes_144() {
        let report = run_diagnostic_program();
        assert!(report.passed);
        assert_eq!(report.result_v0, 144);
    }

    #[test]
    fn benchmark_executes_exact_cycles() {
        let report = run_step_benchmark(5_000);
        assert!(report.passed);
        assert_eq!(report.cycles_executed, 5_000);
    }
}
