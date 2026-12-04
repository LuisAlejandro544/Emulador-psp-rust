//! Subsistema HLE (High-Level Emulation) y despachador de `SYSCALL` para ejecutables comerciales y PRX.
//! Módulos soportados:
//! - `sceDisplay`: framebuffer, formatos de píxel y sincronía VBlank.
//! - `sceCtrl`: lectura de botones digitales y stick analógico desde Android.
//! - `ThreadManForUser`: hilos cooperativos, semáforos, EventFlags, LwMutex y reloj del sistema.
//! - `SysMemUserForUser` / `UtilsForUser` / `LoadExecForUser`: asignación de memoria, caché e RNG.
//! - `IoFileMgrForUser`: lectura síncrona y asíncrona (`sceIo*Async`) desde `disc0:/` sobre ISO/CSO.
//! - `ModuleMgrForUser`: carga/arranque dinámico de módulos `.prx` desde disco.
//! - `scePower` / `sceUtility` / `sceGe_user` / `sceAudio`: control de reloj 333 MHz y stubs seguros.

use std::collections::HashMap;
use std::fs::File;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::cpu::CpuCore;
use crate::disc;
use crate::elf_loader;
use crate::memory::{PixelFormat, USER_MEMORY_BASE, VRAM_BASE, VRAM_SIZE};
use crate::prx_loader::PrxExport;

/// Acción solicitada al hilo de ejecución CPU tras atender una llamada HLE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyscallAction {
    Continue,
    YieldFrame,
    Halt,
}

/// Entrada registrada en la tabla de stubs dinámicos durante la carga del ELF32/PRX.
#[derive(Debug, Clone)]
pub struct StubEntry {
    pub library: String,
    pub nid: u32,
    pub stub_addr: u32,
}

#[derive(Debug, Clone)]
struct HleThread {
    entry: u32,
    regs: [u32; 32],
    pc: u32,
    started: bool,
    finished: bool,
}

#[derive(Debug, Clone)]
struct OpenFile {
    data: Vec<u8>,
    cursor: usize,
    last_async_result: i64,
}

#[derive(Debug, Clone)]
struct LoadedModule {
    name: String,
    entry_pc: u32,
    gp: u32,
}

/// Estado HLE completo para una sesión de ejecución ELF32 / PRX.
pub struct HleState {
    stubs: HashMap<u32, StubEntry>,
    prx_exports: HashMap<(String, u32), u32>,
    loaded_modules: HashMap<u32, LoadedModule>,
    next_syscall_id: u32,
    next_handle: u32,
    heap_cursor: u32,
    heap_end: u32,
    mem_blocks: HashMap<u32, (u32, u32)>,
    threads: HashMap<u32, HleThread>,
    active_thread_id: u32,
    thread_queue: Vec<u32>,
    semaphores: HashMap<u32, i32>,
    event_flags: HashMap<u32, u32>,
    lw_mutexes: HashMap<u32, i32>,
    open_files: HashMap<i32, OpenFile>,
    disc_file: Option<Arc<Mutex<File>>>,
    rng_state: u32,
    pub vblank_count: u64,
    pub syscalls_handled: u64,
    pub unknown_nids_hit: u64,
    start_time: Instant,
}

impl Default for HleState {
    fn default() -> Self {
        Self::new()
    }
}

impl HleState {
    pub fn new() -> Self {
        let mut threads = HashMap::new();
        threads.insert(
            1,
            HleThread {
                entry: USER_MEMORY_BASE,
                regs: [0; 32],
                pc: USER_MEMORY_BASE,
                started: true,
                finished: false,
            },
        );
        Self {
            stubs: HashMap::new(),
            prx_exports: HashMap::new(),
            loaded_modules: HashMap::new(),
            next_syscall_id: 1,
            next_handle: 10,
            heap_cursor: USER_MEMORY_BASE + 0x0040_0000,
            heap_end: 0x0BFC_0000,
            mem_blocks: HashMap::new(),
            threads,
            active_thread_id: 1,
            thread_queue: Vec::new(),
            semaphores: HashMap::new(),
            event_flags: HashMap::new(),
            lw_mutexes: HashMap::new(),
            open_files: HashMap::new(),
            disc_file: None,
            rng_state: 0x1357_2468,
            vblank_count: 0,
            syscalls_handled: 0,
            unknown_nids_hit: 0,
            start_time: Instant::now(),
        }
    }

    pub fn reset(&mut self, heap_start: u32) {
        *self = Self::new();
        let aligned = (heap_start.max(USER_MEMORY_BASE + 0x1000) + 0xFF) & !0xFF;
        self.heap_cursor = aligned;
    }

    pub fn set_disc_file(&mut self, file: Option<File>) {
        self.disc_file = file.map(|f| Arc::new(Mutex::new(f)));
    }

    pub fn register_prx_exports(&mut self, exports: Vec<PrxExport>) {
        for exp in exports {
            self.prx_exports.insert((exp.library, exp.nid), exp.func_addr);
        }
    }

    pub fn lookup_prx_export(&self, library: &str, nid: u32) -> Option<u32> {
        self.prx_exports.get(&(library.to_string(), nid)).copied()
    }

    /// Registra un stub `(library, nid, stub_addr)` y asigna un código `SYSCALL` único (>= 1).
    pub fn register_stub(&mut self, library: String, nid: u32, stub_addr: u32) -> u32 {
        let id = self.next_syscall_id;
        self.next_syscall_id = self.next_syscall_id.saturating_add(1);
        self.stubs.insert(
            id,
            StubEntry {
                library,
                nid,
                stub_addr,
            },
        );
        id
    }

    pub fn stub_count(&self) -> usize {
        self.stubs.len()
    }

    /// Atiende una instrucción `SYSCALL <code>` disparada por `CpuCore`.
    pub fn dispatch_syscall(
        &mut self,
        code: u32,
        cpu: &mut CpuCore,
        input_mask: u32,
        analog_x: u8,
        analog_y: u8,
    ) -> SyscallAction {
        if code == 0 {
            cpu.halted = true;
            return SyscallAction::Halt;
        }

        let Some(entry) = self.stubs.get(&code).cloned() else {
            return SyscallAction::Continue;
        };

        self.syscalls_handled = self.syscalls_handled.saturating_add(1);
        let a0 = cpu.regs[4];
        let a1 = cpu.regs[5];
        let a2 = cpu.regs[6];
        let a3 = cpu.regs[7];
        let t0 = cpu.regs[8];

        match entry.library.as_str() {
            "sceDisplay" | "sceDisplay_driver" => match entry.nid {
                0x0E20F177 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x289D82FE => {
                    let format = PixelFormat::from_u32(a2);
                    cpu.memory.set_framebuffer(a0, a1 as usize, format);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xEEDA2E54 => {
                    if a0 != 0 {
                        let addr = if cpu.memory.fb_in_main_ram {
                            0x0800_0000 + cpu.memory.fb_ram_offset as u32
                        } else {
                            VRAM_BASE + cpu.memory.fb_vram_offset as u32
                        };
                        cpu.memory.write_u32(a0, addr);
                    }
                    if a1 != 0 {
                        cpu.memory.write_u32(a1, cpu.memory.fb_stride as u32);
                    }
                    if a2 != 0 {
                        cpu.memory.write_u32(a2, cpu.memory.fb_format as u32);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x984C27E7 | 0x46F186C3 | 0x36CDFADE | 0x8EB9EC49 => {
                    self.vblank_count = self.vblank_count.saturating_add(1);
                    cpu.set_reg(2, 0);
                    SyscallAction::YieldFrame
                }
                0x9C6EAAD7 => {
                    cpu.set_reg(2, self.vblank_count as u32);
                    SyscallAction::Continue
                }
                0x773DD3A3 => {
                    cpu.set_reg(2, ((cpu.cycles / 200) % 286) as u32);
                    SyscallAction::Continue
                }
                0xDBA6C4C4 => {
                    cpu.fpu[0] = 59.94;
                    cpu.set_reg(2, 59.94f32.to_bits());
                    SyscallAction::Continue
                }
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "sceCtrl" | "sceCtrl_driver" => match entry.nid {
                0x6A2774F3 | 0x1F4011E6 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xDA6B76A1 => {
                    if a0 != 0 {
                        cpu.memory.write_u32(a0, 1);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x1F803938 | 0x3A622550 | 0x60B81F86 | 0xC152080A => {
                    let count = a1.clamp(1, 64);
                    let negative = matches!(entry.nid, 0x60B81F86 | 0xC152080A);
                    let mask = if negative { !input_mask } else { input_mask };
                    let timestamp = self.start_time.elapsed().as_micros() as u32;

                    for i in 0..count {
                        let base = a0.wrapping_add(i * 16);
                        cpu.memory.write_u32(base, timestamp);
                        cpu.memory.write_u32(base.wrapping_add(4), mask);
                        cpu.memory.write_u8(base.wrapping_add(8), analog_x);
                        cpu.memory.write_u8(base.wrapping_add(9), analog_y);
                        for pad in 10..16 {
                            cpu.memory.write_u8(base.wrapping_add(pad), 0);
                        }
                    }
                    cpu.set_reg(2, count);
                    SyscallAction::Continue
                }
                0xB1D0E5CD | 0x0B588501 => {
                    if a0 != 0 {
                        cpu.memory.write_u32(a0, input_mask);
                        cpu.memory.write_u32(a0.wrapping_add(4), 0);
                        cpu.memory.write_u32(a0.wrapping_add(8), input_mask);
                        cpu.memory.write_u32(a0.wrapping_add(12), 0);
                    }
                    cpu.set_reg(2, 1);
                    SyscallAction::Continue
                }
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "ThreadManForUser" => match entry.nid {
                0x446D8DE6 => {
                    let thid = self.alloc_handle();
                    let name = cpu.memory.read_cstr(a0, 48);
                    log::debug!("HLE sceKernelCreateThread id={thid} name={name} entry=0x{a1:08X}");
                    let stack_size = a3.clamp(4096, 512 * 1024);
                    let sp = self.alloc_raw(stack_size).wrapping_add(stack_size - 64);
                    let mut regs = [0u32; 32];
                    regs[29] = sp;
                    regs[28] = cpu.regs[28];
                    self.threads.insert(
                        thid,
                        HleThread {
                            entry: a1,
                            regs,
                            pc: a1,
                            started: false,
                            finished: false,
                        },
                    );
                    cpu.set_reg(2, thid);
                    SyscallAction::Continue
                }
                0xF475845D => {
                    if let Some(th) = self.threads.get_mut(&a0) {
                        th.regs[4] = a1;
                        th.regs[5] = a2;
                        th.pc = th.entry;
                        th.started = true;
                        th.finished = false;
                        if a0 != self.active_thread_id && !self.thread_queue.contains(&a0) {
                            self.thread_queue.push(a0);
                        }
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8002_0198u32);
                    }
                    SyscallAction::Continue
                }
                0xAA73C935 | 0x809CE29B => {
                    if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                        th.finished = true;
                    }
                    if !self.switch_to_next_thread(cpu) {
                        cpu.halted = true;
                        return SyscallAction::Halt;
                    }
                    SyscallAction::Continue
                }
                0x9FA03CD3 | 0x278C0DF5 | 0xD59EAD2F | 0x349D6D6C => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xCEADEB47 | 0x68DA9E36 | 0x9ACE131E | 0x82826F70 => {
                    cpu.set_reg(2, 0);
                    if !self.thread_queue.is_empty() {
                        self.switch_to_next_thread(cpu);
                    }
                    if a0 >= 8_000 || matches!(entry.nid, 0x9ACE131E | 0x82826F70) {
                        SyscallAction::YieldFrame
                    } else {
                        SyscallAction::Continue
                    }
                }
                0x293B45B8 => {
                    cpu.set_reg(2, self.active_thread_id);
                    SyscallAction::Continue
                }
                0xE81CAF8F => {
                    let cb_id = self.alloc_handle();
                    cpu.set_reg(2, cb_id);
                    SyscallAction::Continue
                }
                0x369ED59D | 0x91E4F6A7 => {
                    let us = self.start_time.elapsed().as_micros() as u32;
                    cpu.set_reg(2, us);
                    SyscallAction::Continue
                }
                0x82BC5777 => {
                    let us = self.start_time.elapsed().as_micros() as u64;
                    cpu.set_reg(2, us as u32);
                    cpu.set_reg(3, (us >> 32) as u32);
                    SyscallAction::Continue
                }
                0x27C55C9E => {
                    let secs = self.start_time.elapsed().as_secs() as u32;
                    if a0 != 0 {
                        cpu.memory.write_u32(a0, secs);
                    }
                    cpu.set_reg(2, secs);
                    SyscallAction::Continue
                }
                // Semaphores
                0xD6DA4BA1 => {
                    let sid = self.alloc_handle();
                    self.semaphores.insert(sid, a2 as i32);
                    cpu.set_reg(2, sid);
                    SyscallAction::Continue
                }
                0x4E3A1105 => {
                    if let Some(count) = self.semaphores.get_mut(&a0) {
                        *count = (*count - a1 as i32).max(0);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x3F53E640 => {
                    if let Some(count) = self.semaphores.get_mut(&a0) {
                        *count += a1 as i32;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x28B6489C => {
                    self.semaphores.remove(&a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // EventFlags
                0x55C20A00 => {
                    let eid = self.alloc_handle();
                    self.event_flags.insert(eid, a2);
                    cpu.set_reg(2, eid);
                    SyscallAction::Continue
                }
                0x1FB15A32 => {
                    if let Some(bits) = self.event_flags.get_mut(&a0) {
                        *bits |= a1;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x812346E4 => {
                    if let Some(bits) = self.event_flags.get_mut(&a0) {
                        *bits &= a1;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x402FCF22 | 0x328C546A | 0x30FD48F0 => {
                    let current = self.event_flags.get(&a0).copied().unwrap_or(a1);
                    if a3 != 0 {
                        cpu.memory.write_u32(a3, current);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xEF9E4C70 => {
                    self.event_flags.remove(&a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // LwMutex
                0x19CFF145 => {
                    let mid = self.alloc_handle();
                    self.lw_mutexes.insert(mid, a2 as i32);
                    if a0 != 0 {
                        cpu.memory.write_u32(a0, mid);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xBEA46419 => {
                    if a0 != 0 {
                        let mid = cpu.memory.read_u32(a0);
                        if let Some(lock) = self.lw_mutexes.get_mut(&mid) {
                            *lock += 1;
                        }
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x15B6446B => {
                    if a0 != 0 {
                        let mid = cpu.memory.read_u32(a0);
                        if let Some(lock) = self.lw_mutexes.get_mut(&mid) {
                            *lock = (*lock - 1).max(0);
                        }
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x60107536 => {
                    if a0 != 0 {
                        let mid = cpu.memory.read_u32(a0);
                        self.lw_mutexes.remove(&mid);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "SysMemUserForUser" => match entry.nid {
                0x237DBD4F => {
                    let size = a3.max(16);
                    let ptr = if t0 != 0 && a2 == 2 { t0 } else { self.alloc_raw(size) };
                    let uid = self.alloc_handle();
                    self.mem_blocks.insert(uid, (ptr, size));
                    cpu.set_reg(2, uid);
                    SyscallAction::Continue
                }
                0x9D9A5BA1 => {
                    let addr = self.mem_blocks.get(&a0).map(|(p, _)| *p).unwrap_or(0);
                    cpu.set_reg(2, addr);
                    SyscallAction::Continue
                }
                0xB6D61D02 => {
                    self.mem_blocks.remove(&a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xA291F107 | 0xF919F628 => {
                    let free = self.heap_end.saturating_sub(self.heap_cursor);
                    cpu.set_reg(2, free);
                    SyscallAction::Continue
                }
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "ModuleMgrForUser" => match entry.nid {
                // sceKernelLoadModule(path, flags, option) / LoadModuleByID / LoadModuleMs
                0x977DE386 | 0x710F61B5 => {
                    let path = cpu.memory.read_cstr(a0, 260);
                    let clean_path = path
                        .trim_start_matches("disc0:/")
                        .trim_start_matches("umd0:/")
                        .trim_start_matches('/');
                    let mod_bytes_opt = self.disc_file.as_ref().and_then(|d| {
                        d.lock()
                            .ok()
                            .and_then(|mut f| disc::read_disc_path_from_file(&mut *f, clean_path).ok())
                    });
                    if let Some(mod_bytes) = mod_bytes_opt {
                        let load_base = self.alloc_raw(256 * 1024);
                        if let Ok(info) = elf_loader::load_prx_module(&mod_bytes, load_base, cpu, self) {
                            if info.end_addr > self.heap_cursor {
                                self.heap_cursor = (info.end_addr + 0xFF) & !0xFF;
                            }
                            let mod_id = self.alloc_handle();
                            self.loaded_modules.insert(
                                mod_id,
                                LoadedModule {
                                    name: info.name,
                                    entry_pc: info.entry_pc,
                                    gp: info.gp,
                                },
                            );
                            cpu.set_reg(2, mod_id);
                            return SyscallAction::Continue;
                        }
                    }
                    cpu.set_reg(2, 0x8002_0139u32);
                    SyscallAction::Continue
                }
                0xB7F46618 => {
                    if let Some(of) = self.open_files.get(&(a0 as i32)).cloned() {
                        let load_base = self.alloc_raw(256 * 1024);
                        if let Ok(info) = elf_loader::load_prx_module(&of.data, load_base, cpu, self) {
                            if info.end_addr > self.heap_cursor {
                                self.heap_cursor = (info.end_addr + 0xFF) & !0xFF;
                            }
                            let mod_id = self.alloc_handle();
                            self.loaded_modules.insert(
                                mod_id,
                                LoadedModule {
                                    name: info.name,
                                    entry_pc: info.entry_pc,
                                    gp: info.gp,
                                },
                            );
                            cpu.set_reg(2, mod_id);
                            return SyscallAction::Continue;
                        }
                    }
                    cpu.set_reg(2, 0x8002_0139u32);
                    SyscallAction::Continue
                }
                // sceKernelStartModule(modid, argsize, argp, status, option)
                0x50F0C1EC => {
                    if let Some(m) = self.loaded_modules.get(&a0).cloned() {
                        if m.entry_pc != 0 {
                            let thid = self.alloc_handle();
                            let sp = self.alloc_raw(32 * 1024).wrapping_add(32 * 1024 - 64);
                            let mut regs = [0u32; 32];
                            regs[4] = a1;
                            regs[5] = a2;
                            regs[28] = m.gp;
                            regs[29] = sp;
                            self.threads.insert(
                                thid,
                                HleThread {
                                    entry: m.entry_pc,
                                    regs,
                                    pc: m.entry_pc,
                                    started: true,
                                    finished: false,
                                },
                            );
                            self.thread_queue.push(thid);
                        }
                        if a3 != 0 {
                            cpu.memory.write_u32(a3, 0);
                        }
                        cpu.set_reg(2, a0);
                    } else {
                        cpu.set_reg(2, 0);
                    }
                    SyscallAction::Continue
                }
                0xD1FF982A | 0x2E0911AA | 0xD675EBB8 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xF0A26395 => {
                    let target = cpu.memory.read_cstr(a0, 64);
                    let found = self
                        .loaded_modules
                        .iter()
                        .find(|(_, m)| m.name == target)
                        .map(|(id, _)| *id)
                        .unwrap_or(0x8002_013Bu32);
                    cpu.set_reg(2, found);
                    SyscallAction::Continue
                }
                0x644395E2 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "scePower" => match entry.nid {
                // scePowerSetClockFrequency(pllfreq, cpufreq, busfreq)
                0x737486F2 => {
                    if a1 >= 66 && a1 <= 333 {
                        cpu.clock_mhz = a1;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xFEE03A2F => {
                    cpu.set_reg(2, cpu.clock_mhz);
                    SyscallAction::Continue
                }
                0x478FE6F5 => {
                    cpu.set_reg(2, cpu.clock_mhz / 2);
                    SyscallAction::Continue
                }
                0x0AFD0D8B => {
                    cpu.set_reg(2, 1);
                    SyscallAction::Continue
                }
                0x2085D15D => {
                    cpu.set_reg(2, 100);
                    SyscallAction::Continue
                }
                0xEFD3C963 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "sceUtility" => match entry.nid {
                0x2A2B3DE0 | 0xE49BFE92 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xA5DA2406 => {
                    if a1 != 0 {
                        let val = match a0 {
                            8 => 1, // Language: English
                            9 => 1, // Button assign: X = Confirm
                            _ => 0,
                        };
                        cpu.memory.write_u32(a1, val);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x34B78343 => {
                    if a1 != 0 && a2 > 0 {
                        cpu.memory.write_bytes(a1, b"NovaUser\0");
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "LoadExecForUser" => match entry.nid {
                0x05572A5F => {
                    cpu.halted = true;
                    cpu.set_reg(2, 0);
                    SyscallAction::Halt
                }
                0x4AC57943 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "UtilsForUser" => match entry.nid {
                0x79D1C3FA | 0xB435DEC5 | 0x3EE30821 | 0x34B9FA9E => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x920F104A => {
                    cpu.invalidate_icache();
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xE860E75E => {
                    self.rng_state = if a1 == 0 { 0x1234_5678 } else { a1 };
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x06FB8A63 => {
                    self.rng_state ^= self.rng_state << 13;
                    self.rng_state ^= self.rng_state >> 17;
                    self.rng_state ^= self.rng_state << 5;
                    cpu.set_reg(2, self.rng_state);
                    SyscallAction::Continue
                }
                0x27CC57F0 => {
                    let secs = self.start_time.elapsed().as_secs() as u32;
                    if a0 != 0 {
                        cpu.memory.write_u32(a0, secs);
                    }
                    cpu.set_reg(2, secs);
                    SyscallAction::Continue
                }
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "IoFileMgrForUser" => match entry.nid {
                0x109F50BC | 0x89AA9906 => {
                    let path = cpu.memory.read_cstr(a0, 260);
                    let clean_path = path
                        .trim_start_matches("disc0:/")
                        .trim_start_matches("umd0:/")
                        .trim_start_matches('/');

                    let file_bytes_opt = self.disc_file.as_ref().and_then(|d| {
                        d.lock()
                            .ok()
                            .and_then(|mut f| disc::read_disc_path_from_file(&mut *f, clean_path).ok())
                    });
                    if let Some(bytes) = file_bytes_opt {
                        let fd = self.alloc_handle() as i32;
                        self.open_files.insert(
                            fd,
                            OpenFile {
                                data: bytes,
                                cursor: 0,
                                last_async_result: fd as i64,
                            },
                        );
                        cpu.set_reg(2, fd as u32);
                        return SyscallAction::Continue;
                    }
                    cpu.set_reg(2, 0x8001_0002u32);
                    SyscallAction::Continue
                }
                0x6A638D83 | 0xA0B5A7C2 => {
                    let fd = a0 as i32;
                    let is_async = entry.nid == 0xA0B5A7C2;
                    if let Some(of) = self.open_files.get_mut(&fd) {
                        let req = (a2 as usize).min(of.data.len().saturating_sub(of.cursor));
                        if req > 0 {
                            cpu.memory.write_bytes(a1, &of.data[of.cursor..of.cursor + req]);
                            of.cursor += req;
                        }
                        of.last_async_result = req as i64;
                        cpu.set_reg(2, if is_async { 0 } else { req as u32 });
                    } else {
                        cpu.set_reg(2, 0x8001_0009u32);
                    }
                    SyscallAction::Continue
                }
                0xE23EEC33 | 0x35DBD746 | 0x3251EA56 => {
                    let fd = a0 as i32;
                    let res = self
                        .open_files
                        .get(&fd)
                        .map(|of| of.last_async_result)
                        .unwrap_or(0);
                    if a1 != 0 {
                        cpu.memory.write_u32(a1, res as u32);
                        cpu.memory.write_u32(a1.wrapping_add(4), ((res as u64) >> 32) as u32);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x42EC03AC => {
                    let fd = a0 as i32;
                    if fd == 1 || fd == 2 {
                        let raw = cpu.memory.read_bytes(a1, (a2 as usize).min(512));
                        let msg = String::from_utf8_lossy(&raw);
                        log::info!("[Guest stdout/stderr] {}", msg.trim_end());
                    }
                    cpu.set_reg(2, a2);
                    SyscallAction::Continue
                }
                0x27EB27B8 | 0x68963324 => {
                    let fd = a0 as i32;
                    let (offset, whence) = if entry.nid == 0x27EB27B8 {
                        let off64 = (a2 as u64) | ((a3 as u64) << 32);
                        (off64 as i64, t0)
                    } else {
                        ((a1 as i32) as i64, a2)
                    };
                    if let Some(of) = self.open_files.get_mut(&fd) {
                        let base = match whence {
                            0 => 0i64,
                            1 => of.cursor as i64,
                            2 => of.data.len() as i64,
                            _ => of.cursor as i64,
                        };
                        let next = (base + offset).clamp(0, of.data.len() as i64) as usize;
                        of.cursor = next;
                        cpu.set_reg(2, next as u32);
                        if entry.nid == 0x27EB27B8 {
                            cpu.set_reg(3, ((next as u64) >> 32) as u32);
                        }
                    } else {
                        cpu.set_reg(2, 0x8001_0009u32);
                    }
                    SyscallAction::Continue
                }
                0x810C4BC3 | 0xFF5940B6 => {
                    self.open_files.remove(&(a0 as i32));
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xB29DDF9C | 0xEB092469 => {
                    cpu.set_reg(2, 0x8001_0002u32);
                    SyscallAction::Continue
                }
                0xACE946E8 => {
                    let path = cpu.memory.read_cstr(a0, 260);
                    let clean_path = path
                        .trim_start_matches("disc0:/")
                        .trim_start_matches("umd0:/")
                        .trim_start_matches('/');
                    let stat_bytes_opt = self.disc_file.as_ref().and_then(|d| {
                        d.lock()
                            .ok()
                            .and_then(|mut f| disc::read_disc_path_from_file(&mut *f, clean_path).ok())
                    });
                    if let Some(bytes) = stat_bytes_opt {
                        if a1 != 0 {
                            cpu.memory.write_u32(a1, 0x2000);
                            cpu.memory.write_u32(a1.wrapping_add(4), 0);
                            cpu.memory.write_u32(a1.wrapping_add(8), bytes.len() as u32);
                            cpu.memory.write_u32(a1.wrapping_add(12), 0);
                        }
                        cpu.set_reg(2, 0);
                        return SyscallAction::Continue;
                    }
                    cpu.set_reg(2, 0x8001_0002u32);
                    SyscallAction::Continue
                }
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "sceGe_user" => match entry.nid {
                0xE47E40E4 => {
                    cpu.set_reg(2, VRAM_BASE);
                    SyscallAction::Continue
                }
                0x1F6752AD => {
                    cpu.set_reg(2, VRAM_SIZE as u32);
                    SyscallAction::Continue
                }
                0xAB49E76A | 0xA4FC06A4 => {
                    let id = self.alloc_handle();
                    cpu.set_reg(2, id);
                    SyscallAction::Continue
                }
                0x03444EB4 | 0xB287BD61 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "sceAudio" => match entry.nid {
                0x5EC81C55 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x6FC46853 | 0x136CAF51 | 0x13F592BC => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            _ => {
                self.unknown_nids_hit += 1;
                cpu.set_reg(2, 0);
                SyscallAction::Continue
            }
        }
    }

    fn alloc_handle(&mut self) -> u32 {
        let h = self.next_handle;
        self.next_handle = self.next_handle.saturating_add(1);
        h
    }

    fn alloc_raw(&mut self, size: u32) -> u32 {
        let aligned_size = (size.max(16) + 63) & !63;
        let ptr = self.heap_cursor;
        if ptr.saturating_add(aligned_size) <= self.heap_end {
            self.heap_cursor = ptr + aligned_size;
            ptr
        } else {
            0
        }
    }

    fn switch_to_next_thread(&mut self, cpu: &mut CpuCore) -> bool {
        if let Some(curr) = self.threads.get_mut(&self.active_thread_id) {
            curr.regs = cpu.regs;
            curr.pc = cpu.pc;
        }
        if let Some(next_id) = self.thread_queue.first().copied() {
            self.thread_queue.remove(0);
            if let Some(curr) = self.threads.get(&self.active_thread_id)
                && !curr.finished
                && !self.thread_queue.contains(&self.active_thread_id)
            {
                self.thread_queue.push(self.active_thread_id);
            }
            if let Some(next) = self.threads.get(&next_id)
                && next.started
                && !next.finished
            {
                self.active_thread_id = next_id;
                cpu.regs = next.regs;
                cpu.pc = next.pc;
                cpu.clear_pending_branch();
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::VRAM_BASE;

    #[test]
    fn hle_updates_display_framebuffer_and_reads_controls() {
        let mut cpu = CpuCore::new();
        let mut hle = HleState::new();

        let disp_id = hle.register_stub("sceDisplay".into(), 0x289D82FE, USER_MEMORY_BASE);
        let ctrl_id = hle.register_stub("sceCtrl".into(), 0x1F803938, USER_MEMORY_BASE + 8);

        cpu.regs[4] = VRAM_BASE;
        cpu.regs[5] = 512;
        cpu.regs[6] = 0;
        cpu.regs[7] = 1;
        let act = hle.dispatch_syscall(disp_id, &mut cpu, 0, 128, 128);
        assert_eq!(act, SyscallAction::Continue);
        assert_eq!(cpu.memory.fb_format, PixelFormat::Rgb565);

        let buf_addr = USER_MEMORY_BASE + 0x2000;
        cpu.regs[4] = buf_addr;
        cpu.regs[5] = 1;
        let act2 = hle.dispatch_syscall(ctrl_id, &mut cpu, 0x4100, 200, 40);
        assert_eq!(act2, SyscallAction::Continue);
        assert_eq!(cpu.regs[2], 1);
        assert_eq!(cpu.memory.read_u32(buf_addr + 4), 0x4100);
        assert_eq!(cpu.memory.read_u8(buf_addr + 8), 200);
        assert_eq!(cpu.memory.read_u8(buf_addr + 9), 40);
    }

    #[test]
    fn hle_sets_333mhz_power_clock_and_event_flags() {
        let mut cpu = CpuCore::new();
        let mut hle = HleState::new();
        let pwr_set = hle.register_stub("scePower".into(), 0x737486F2, USER_MEMORY_BASE);
        let ef_create = hle.register_stub("ThreadManForUser".into(), 0x55C20A00, USER_MEMORY_BASE + 8);
        let ef_set = hle.register_stub("ThreadManForUser".into(), 0x1FB15A32, USER_MEMORY_BASE + 16);

        cpu.regs[4] = 333;
        cpu.regs[5] = 333;
        cpu.regs[6] = 166;
        hle.dispatch_syscall(pwr_set, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.clock_mhz, 333);
        assert_eq!(cpu.frame_cycle_budget(), 5_550_000);

        cpu.regs[4] = 0;
        cpu.regs[5] = 0;
        cpu.regs[6] = 0x01;
        hle.dispatch_syscall(ef_create, &mut cpu, 0, 128, 128);
        let eid = cpu.regs[2];

        cpu.regs[4] = eid;
        cpu.regs[5] = 0x04;
        hle.dispatch_syscall(ef_set, &mut cpu, 0, 128, 128);
        assert_eq!(hle.event_flags.get(&eid).copied(), Some(0x05));
    }
}
