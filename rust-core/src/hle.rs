//! Subsistema HLE (High-Level Emulation) y despachador de `SYSCALL` para ejecutables comerciales y PRX.
//! Módulos soportados:
//! - `sceDisplay`: framebuffer, formatos de píxel y sincronía VBlank.
//! - `sceCtrl`: lectura de botones digitales y stick analógico desde Android.
//! - `ThreadManForUser`: planificador real de hilos con esperas (`Delay`, `Semaphore`, `EventFlag`, `Sleep`,
//!   `ThreadEnd`, `LwMutex`), timeouts y ejecución real de callbacks MIPS mediante trampolín `SYSCALL`.
//! - `SysMemUserForUser` / `UtilsForUser` / `LoadExecForUser` / `sceDmac`: memoria, caché, RNG y DMA a VRAM.
//! - `IoFileMgrForUser`: lectura real en streaming (`disc0:/`) y lectura/escritura persistente en `ms0:/`.
//! - `sceUmdUser`: estado de disco UMD (`CheckMedium`, `Activate`, `GetDriveStat`, `WaitDriveStat`, callbacks).
//! - `sceUtility`: `sceUtilitySavedataInitStart` / `Update` / `GetStatus` / `ShutdownStart` sobre `ms0:/PSP/SAVEDATA/`.
//! - `sceGe_user`: cola real de Display Lists conectada a `GeEngine` (rasterización 2D/3D hacia VRAM).
//! - `ModuleMgrForUser` / `scePower` / `sceAudio`: carga dinámica PRX, reloj 333 MHz y stubs seguros.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::cpu::CpuCore;
use crate::disc::{DiscImage, IsoEntry};
use crate::elf_loader;
use crate::ge::{GeCallbacks, GeEngine};
use crate::memory::{MemoryBus, PixelFormat, USER_MEMORY_BASE, VRAM_BASE, VRAM_SIZE};
use crate::prx_loader::PrxExport;

const CALLBACK_RETURN_SYSCALL: u32 = 0x000F_FF01;

const SCE_KERNEL_ERROR_WAIT_TIMEOUT: u32 = 0x8002_01A9;
const SCE_UTILITY_SAVEDATA_ERROR_LOAD_NO_DATA: u32 = 0x8011_0307;
const SCE_UTILITY_SAVEDATA_ERROR_DELETE_NO_DATA: u32 = 0x8011_0347;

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
enum ThreadWait {
    Delay { wake_at_us: u64 },
    Semaphore { id: u32, need: i32, timeout_us: Option<u64> },
    EventFlag {
        id: u32,
        pattern: u32,
        mode: u32,
        out_bits_addr: u32,
        timeout_us: Option<u64>,
    },
    LwMutex { id: u32, count: i32, timeout_us: Option<u64> },
    ThreadEnd { target_thid: u32, timeout_us: Option<u64> },
    Sleep,
}

#[derive(Debug, Clone)]
struct SavedCallbackFrame {
    regs: [u32; 32],
    pc: u32,
    hi: u32,
    lo: u32,
    resume_v0: u32,
}

#[derive(Debug, Clone)]
struct HleCallback {
    thread_id: u32,
    func_addr: u32,
    common_arg: u32,
    gp: u32,
    notify_count: i32,
    notify_arg: i32,
    pending: bool,
}

#[derive(Debug, Clone)]
struct HleThread {
    entry: u32,
    regs: [u32; 32],
    pc: u32,
    hi: u32,
    lo: u32,
    priority: i32,
    started: bool,
    finished: bool,
    exit_status: i32,
    wakeup_count: i32,
    wait: Option<ThreadWait>,
    cb_stack: Vec<SavedCallbackFrame>,
}

#[derive(Debug, Clone)]
struct HleSemaphore {
    count: i32,
    max_count: i32,
}

enum OpenFileSource {
    DiscStream { lba: u32, size: u64 },
    HostFile(File),
}

struct OpenFile {
    source: OpenFileSource,
    cursor: u64,
    last_async_result: i64,
}

impl OpenFile {
    fn len(&mut self) -> u64 {
        match &mut self.source {
            OpenFileSource::DiscStream { size, .. } => *size,
            OpenFileSource::HostFile(f) => f.metadata().map(|m| m.len()).unwrap_or(0),
        }
    }
}

#[derive(Debug, Clone)]
struct OpenDir {
    entries: Vec<IsoEntry>,
    cursor: usize,
}

#[derive(Debug, Clone)]
struct LoadedModule {
    name: String,
    entry_pc: u32,
    gp: u32,
}

#[derive(Debug, Clone)]
enum VfsPath {
    Disc(String),
    Memstick(String),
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
    callbacks: HashMap<u32, HleCallback>,
    cb_trampoline_addr: u32,
    semaphores: HashMap<u32, HleSemaphore>,
    event_flags: HashMap<u32, u32>,
    lw_mutexes: HashMap<u32, i32>,
    open_files: HashMap<i32, OpenFile>,
    open_dirs: HashMap<i32, OpenDir>,
    cwd: String,
    disc_image: Option<Arc<Mutex<DiscImage<File>>>>,
    ms0_root: PathBuf,
    umd_activated: bool,
    umd_callback_id: Option<u32>,
    savedata_status: u32,
    msg_dialog_status: u32,
    ge: GeEngine,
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
                hi: 0,
                lo: 0,
                priority: 32,
                started: true,
                finished: false,
                exit_status: 0,
                wakeup_count: 0,
                wait: None,
                cb_stack: Vec::new(),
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
            callbacks: HashMap::new(),
            cb_trampoline_addr: 0,
            semaphores: HashMap::new(),
            event_flags: HashMap::new(),
            lw_mutexes: HashMap::new(),
            open_files: HashMap::new(),
            open_dirs: HashMap::new(),
            cwd: String::new(),
            disc_image: None,
            ms0_root: std::env::temp_dir().join("novaportable_memstick"),
            umd_activated: false,
            umd_callback_id: None,
            savedata_status: 0,
            msg_dialog_status: 0,
            ge: GeEngine::new(),
            rng_state: 0x1357_2468,
            vblank_count: 0,
            syscalls_handled: 0,
            unknown_nids_hit: 0,
            start_time: Instant::now(),
        }
    }

    pub fn reset(&mut self, heap_start: u32) {
        let saved_ms0 = self.ms0_root.clone();
        *self = Self::new();
        self.ms0_root = saved_ms0;
        let aligned = (heap_start.max(USER_MEMORY_BASE + 0x1000) + 0xFF) & !0xFF;
        self.heap_cursor = aligned;
    }

    pub fn set_disc_file(&mut self, file: Option<File>) {
        self.disc_image = file
            .and_then(|f| DiscImage::open(f).ok())
            .map(|img| Arc::new(Mutex::new(img)));
    }

    pub fn set_ms0_root(&mut self, root: PathBuf) {
        let _ = fs::create_dir_all(root.join("PSP").join("SAVEDATA"));
        self.ms0_root = root;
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

    fn now_us(&self, cpu: &CpuCore) -> u64 {
        let wall = self.start_time.elapsed().as_micros() as u64;
        let virt = cpu.virtual_cycles / 333;
        wall.max(virt)
    }

    /// Avanza temporizadores de hilos bloqueados y despacha callbacks pendientes al final/inicio de frame.
    pub fn on_frame_tick(&mut self, cpu: &mut CpuCore) {
        self.vblank_count = self.vblank_count.saturating_add(1);
        let now = self.now_us(cpu);
        self.wake_timed_threads(now, &mut cpu.memory);
        self.flush_ge_callbacks(cpu);

        let active_blocked = self
            .threads
            .get(&self.active_thread_id)
            .map(|t| t.wait.is_some() || t.finished)
            .unwrap_or(false);
        if active_blocked {
            let _ = self.switch_to_runnable_thread(cpu);
        }
    }

    /// Indica si el hilo activo está esperando por sincronización/delay o ya finalizó.
    pub fn is_active_thread_waiting(&self) -> bool {
        self.threads
            .get(&self.active_thread_id)
            .map(|t| t.wait.is_some() || t.finished)
            .unwrap_or(false)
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

        if code == CALLBACK_RETURN_SYSCALL {
            if let Some(th) = self.threads.get_mut(&self.active_thread_id)
                && let Some(frame) = th.cb_stack.pop()
            {
                cpu.regs = frame.regs;
                cpu.pc = frame.pc;
                cpu.hi = frame.hi;
                cpu.lo = frame.lo;
                cpu.set_reg(2, frame.resume_v0);
                cpu.clear_pending_branch();
                return SyscallAction::Continue;
            }
            return SyscallAction::Continue;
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
                    if matches!(entry.nid, 0x46F186C3 | 0x8EB9EC49) {
                        let _ = self.dispatch_next_callback_on_active(cpu, 0);
                    }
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
                // sceKernelCreateThread(name, entry, initPriority, stackSize, attr, option)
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
                            hi: 0,
                            lo: 0,
                            priority: a2 as i32,
                            started: false,
                            finished: false,
                            exit_status: 0,
                            wakeup_count: 0,
                            wait: None,
                            cb_stack: Vec::new(),
                        },
                    );
                    cpu.set_reg(2, thid);
                    SyscallAction::Continue
                }
                // sceKernelStartThread(thid, arglen, argp)
                0xF475845D => {
                    if let Some(th) = self.threads.get_mut(&a0) {
                        th.regs[4] = a1;
                        th.regs[5] = a2;
                        th.pc = th.entry;
                        th.started = true;
                        th.finished = false;
                        th.wait = None;
                        if a0 != self.active_thread_id && !self.thread_queue.contains(&a0) {
                            self.thread_queue.push(a0);
                        }
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8002_0198u32);
                    }
                    SyscallAction::Continue
                }
                // sceKernelExitThread / sceKernelExitDeleteThread
                0xAA73C935 | 0x809CE29B => {
                    let exit_code = a0 as i32;
                    let exiting_id = self.active_thread_id;
                    if let Some(th) = self.threads.get_mut(&exiting_id) {
                        th.finished = true;
                        th.exit_status = exit_code;
                        th.wait = None;
                    }
                    self.wake_waiting_thread_end(exiting_id, exit_code);
                    if entry.nid == 0x809CE29B {
                        self.threads.remove(&exiting_id);
                    }
                    if !self.switch_to_runnable_thread(cpu) {
                        cpu.halted = true;
                        return SyscallAction::Halt;
                    }
                    SyscallAction::Continue
                }
                // sceKernelDeleteThread / sceKernelTerminateThread / sceKernelTerminateDeleteThread
                0x9FA03CD3 | 0x616403BA | 0x383F7BCC => {
                    if let Some(th) = self.threads.get_mut(&a0) {
                        th.finished = true;
                        th.wait = None;
                    }
                    self.wake_waiting_thread_end(a0, 0);
                    if entry.nid != 0x616403BA && a0 != self.active_thread_id {
                        self.threads.remove(&a0);
                    }
                    self.thread_queue.retain(|&id| id != a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceKernelWaitThreadEnd / sceKernelWaitThreadEndCB
                0x278C0DF5 | 0x840E8133 => {
                    let is_cb = entry.nid == 0x840E8133;
                    let target_done = self
                        .threads
                        .get(&a0)
                        .map(|t| t.finished)
                        .unwrap_or(true);
                    if target_done {
                        cpu.set_reg(2, 0);
                        if is_cb {
                            let _ = self.dispatch_next_callback_on_active(cpu, 0);
                        }
                        return SyscallAction::Continue;
                    }
                    let timeout_us = (a1 != 0).then(|| self.now_us(cpu) + cpu.memory.read_u32(a1) as u64);
                    if let Some(curr) = self.threads.get_mut(&self.active_thread_id) {
                        curr.wait = Some(ThreadWait::ThreadEnd {
                            target_thid: a0,
                            timeout_us,
                        });
                    }
                    if self.switch_to_runnable_thread(cpu) {
                        SyscallAction::Continue
                    } else {
                        SyscallAction::YieldFrame
                    }
                }
                // sceKernelWakeupThread
                0xD59EAD2F => {
                    if let Some(th) = self.threads.get_mut(&a0) {
                        if matches!(th.wait, Some(ThreadWait::Sleep)) {
                            th.wait = None;
                            th.regs[2] = 0;
                            if a0 != self.active_thread_id && !self.thread_queue.contains(&a0) {
                                self.thread_queue.push(a0);
                            }
                        } else {
                            th.wakeup_count += 1;
                        }
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceKernelSleepThread / sceKernelSleepThreadCB
                0x9ACE131E | 0x82826F70 => {
                    let is_cb = entry.nid == 0x82826F70;
                    if is_cb && self.dispatch_next_callback_on_active(cpu, 0) {
                        return SyscallAction::Continue;
                    }
                    let mut should_sleep = false;
                    if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                        if th.wakeup_count > 0 {
                            th.wakeup_count -= 1;
                        } else {
                            th.wait = Some(ThreadWait::Sleep);
                            should_sleep = true;
                        }
                    }
                    cpu.set_reg(2, 0);
                    if should_sleep && !self.switch_to_runnable_thread(cpu) {
                        return SyscallAction::YieldFrame;
                    }
                    SyscallAction::Continue
                }
                // sceKernelDelayThread / sceKernelDelayThreadCB
                0xCEADEB47 | 0x68DA9E36 => {
                    let is_cb = entry.nid == 0x68DA9E36;
                    cpu.set_reg(2, 0);
                    if is_cb && self.dispatch_next_callback_on_active(cpu, 0) {
                        return SyscallAction::Continue;
                    }
                    let delay_us = a0 as u64;
                    if delay_us >= 1_000 {
                        let wake_at = self.now_us(cpu).saturating_add(delay_us);
                        if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                            th.wait = Some(ThreadWait::Delay { wake_at_us: wake_at });
                        }
                        if self.switch_to_runnable_thread(cpu) {
                            return SyscallAction::Continue;
                        }
                        return SyscallAction::YieldFrame;
                    }
                    let _ = self.switch_to_runnable_thread(cpu);
                    SyscallAction::Continue
                }
                // sceKernelCheckCallback
                0x349D6D6C => {
                    if self.dispatch_next_callback_on_active(cpu, 1) {
                        SyscallAction::Continue
                    } else {
                        cpu.set_reg(2, 0);
                        SyscallAction::Continue
                    }
                }
                // sceKernelChangeThreadPriority / RotateThreadReadyQueue / ChangeCurrentThreadAttr
                0x71BC9871 | 0x912354A7 | 0xEA748E31 => {
                    if entry.nid == 0x71BC9871 {
                        let tid = if a0 == 0 { self.active_thread_id } else { a0 };
                        if let Some(th) = self.threads.get_mut(&tid) {
                            th.priority = a1 as i32;
                        }
                    }
                    cpu.set_reg(2, 0);
                    if entry.nid == 0x912354A7 {
                        let _ = self.switch_to_runnable_thread(cpu);
                    }
                    SyscallAction::Continue
                }
                // sceKernelGetThreadId
                0x293B45B8 => {
                    cpu.set_reg(2, self.active_thread_id);
                    SyscallAction::Continue
                }
                // sceKernelGetThreadExitStatus
                0x3B183E26 => {
                    let tid = if a0 == 0 { self.active_thread_id } else { a0 };
                    let status = self.threads.get(&tid).map(|t| t.exit_status as u32).unwrap_or(0);
                    cpu.set_reg(2, status);
                    SyscallAction::Continue
                }
                // sceKernelReferThreadStatus(thid, statusPtr)
                0x17C1684E => {
                    let tid = if a0 == 0 { self.active_thread_id } else { a0 };
                    if a1 != 0
                        && let Some(th) = self.threads.get(&tid)
                    {
                        let status_bits = if th.finished {
                            0x10
                        } else if th.wait.is_some() {
                            0x04
                        } else {
                            0x01
                        };
                        cpu.memory.write_u32(a1.wrapping_add(36), status_bits);
                        cpu.memory.write_u32(a1.wrapping_add(40), th.entry);
                        cpu.memory.write_u32(a1.wrapping_add(48), th.priority as u32);
                        cpu.memory.write_u32(a1.wrapping_add(52), th.priority as u32);
                        cpu.memory.write_u32(a1.wrapping_add(72), th.exit_status as u32);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceKernelCreateCallback(name, func, arg)
                0xE81CAF8F => {
                    let cb_id = self.alloc_handle();
                    self.callbacks.insert(
                        cb_id,
                        HleCallback {
                            thread_id: self.active_thread_id,
                            func_addr: a1,
                            common_arg: a2,
                            gp: cpu.regs[28],
                            notify_count: 0,
                            notify_arg: 0,
                            pending: false,
                        },
                    );
                    cpu.set_reg(2, cb_id);
                    SyscallAction::Continue
                }
                // sceKernelDeleteCallback / NotifyCallback / CancelCallback
                0xEDBA5844 => {
                    self.callbacks.remove(&a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xC11BA8C4 => {
                    if let Some(cb) = self.callbacks.get_mut(&a0) {
                        cb.notify_count += 1;
                        cb.notify_arg = a1 as i32;
                        cb.pending = true;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xBA4051D6 => {
                    if let Some(cb) = self.callbacks.get_mut(&a0) {
                        cb.notify_count = 0;
                        cb.pending = false;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x369ED59D | 0x91E4F6A7 => {
                    let us = self.now_us(cpu) as u32;
                    cpu.set_reg(2, us);
                    SyscallAction::Continue
                }
                0x82BC5777 => {
                    let us = self.now_us(cpu);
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
                // Semaphores: Create / Wait / WaitCB / Poll / Signal / Delete / ReferStatus
                0xD6DA4BA1 => {
                    let sid = self.alloc_handle();
                    self.semaphores.insert(
                        sid,
                        HleSemaphore {
                            count: a2 as i32,
                            max_count: (a3 as i32).max(1),
                        },
                    );
                    cpu.set_reg(2, sid);
                    SyscallAction::Continue
                }
                0x4E3A1105 | 0x6D212BAC => {
                    let is_cb = entry.nid == 0x6D212BAC;
                    let need = (a1 as i32).max(1);
                    let acquired = if let Some(s) = self.semaphores.get_mut(&a0) {
                        if s.count >= need {
                            s.count -= need;
                            true
                        } else {
                            false
                        }
                    } else {
                        cpu.set_reg(2, 0x8002_019Bu32);
                        return SyscallAction::Continue;
                    };
                    if acquired {
                        cpu.set_reg(2, 0);
                        if is_cb {
                            let _ = self.dispatch_next_callback_on_active(cpu, 0);
                        }
                        return SyscallAction::Continue;
                    }
                    let timeout_us = (a2 != 0).then(|| self.now_us(cpu) + cpu.memory.read_u32(a2) as u64);
                    if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                        th.wait = Some(ThreadWait::Semaphore {
                            id: a0,
                            need,
                            timeout_us,
                        });
                    }
                    if self.switch_to_runnable_thread(cpu) {
                        SyscallAction::Continue
                    } else {
                        SyscallAction::YieldFrame
                    }
                }
                0x58B1F937 => {
                    let need = (a1 as i32).max(1);
                    if let Some(s) = self.semaphores.get_mut(&a0) {
                        if s.count >= need {
                            s.count -= need;
                            cpu.set_reg(2, 0);
                        } else {
                            cpu.set_reg(2, SCE_KERNEL_ERROR_WAIT_TIMEOUT);
                        }
                    } else {
                        cpu.set_reg(2, 0x8002_019Bu32);
                    }
                    SyscallAction::Continue
                }
                0x3F53E640 => {
                    if let Some(s) = self.semaphores.get_mut(&a0) {
                        s.count = (s.count + a1 as i32).min(s.max_count);
                    }
                    self.wake_waiting_semaphores(a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x28B6489C => {
                    self.semaphores.remove(&a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xBC6FEBC5 => {
                    if a1 != 0
                        && let Some(s) = self.semaphores.get(&a0)
                    {
                        cpu.memory.write_u32(a1.wrapping_add(44), s.count as u32);
                        cpu.memory.write_u32(a1.wrapping_add(48), s.max_count as u32);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // EventFlags: Create / Set / Clear / Wait / WaitCB / Poll / Delete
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
                    self.wake_waiting_event_flags(a0, &mut cpu.memory);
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
                0x402FCF22 | 0x328C546A => {
                    let is_cb = entry.nid == 0x328C546A;
                    let matched = if let Some(bits) = self.event_flags.get_mut(&a0) {
                        if check_event_flag_match(*bits, a1, a2) {
                            if a3 != 0 {
                                cpu.memory.write_u32(a3, *bits);
                            }
                            apply_event_flag_clear(bits, a1, a2);
                            true
                        } else {
                            false
                        }
                    } else {
                        cpu.set_reg(2, 0x8002_019Cu32);
                        return SyscallAction::Continue;
                    };

                    if matched {
                        cpu.set_reg(2, 0);
                        if is_cb {
                            let _ = self.dispatch_next_callback_on_active(cpu, 0);
                        }
                        return SyscallAction::Continue;
                    }

                    let timeout_ptr = t0;
                    let timeout_us = (timeout_ptr != 0)
                        .then(|| self.now_us(cpu) + cpu.memory.read_u32(timeout_ptr) as u64);
                    if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                        th.wait = Some(ThreadWait::EventFlag {
                            id: a0,
                            pattern: a1,
                            mode: a2,
                            out_bits_addr: a3,
                            timeout_us,
                        });
                    }
                    if self.switch_to_runnable_thread(cpu) {
                        SyscallAction::Continue
                    } else {
                        SyscallAction::YieldFrame
                    }
                }
                0x30FD48F0 => {
                    if let Some(bits) = self.event_flags.get_mut(&a0) {
                        if check_event_flag_match(*bits, a1, a2) {
                            if a3 != 0 {
                                cpu.memory.write_u32(a3, *bits);
                            }
                            apply_event_flag_clear(bits, a1, a2);
                            cpu.set_reg(2, 0);
                        } else {
                            cpu.set_reg(2, SCE_KERNEL_ERROR_WAIT_TIMEOUT);
                        }
                    } else {
                        cpu.set_reg(2, 0x8002_019Cu32);
                    }
                    SyscallAction::Continue
                }
                0xEF9E4C70 => {
                    self.event_flags.remove(&a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // LwMutex: Create / Lock / LockCB / TryLock / Unlock / Delete
                0x19CFF145 => {
                    let mid = self.alloc_handle();
                    self.lw_mutexes.insert(mid, a2 as i32);
                    if a0 != 0 {
                        cpu.memory.write_u32(a0, mid);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xBEA46419 | 0x71040D5C => {
                    let is_cb = entry.nid == 0x71040D5C;
                    if a0 != 0 {
                        let mid = cpu.memory.read_u32(a0);
                        let req = (a1 as i32).max(1);
                        let count = self.lw_mutexes.get(&mid).copied().unwrap_or(0);
                        if count == 0 {
                            self.lw_mutexes.insert(mid, req);
                            cpu.set_reg(2, 0);
                            if is_cb {
                                let _ = self.dispatch_next_callback_on_active(cpu, 0);
                            }
                            return SyscallAction::Continue;
                        }
                        let timeout_us = (a2 != 0).then(|| self.now_us(cpu) + cpu.memory.read_u32(a2) as u64);
                        if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                            th.wait = Some(ThreadWait::LwMutex {
                                id: mid,
                                count: req,
                                timeout_us,
                            });
                        }
                        if self.switch_to_runnable_thread(cpu) {
                            return SyscallAction::Continue;
                        }
                        return SyscallAction::YieldFrame;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xDC692EE3 => {
                    if a0 != 0 {
                        let mid = cpu.memory.read_u32(a0);
                        let count = self.lw_mutexes.get(&mid).copied().unwrap_or(0);
                        if count == 0 {
                            self.lw_mutexes.insert(mid, (a1 as i32).max(1));
                            cpu.set_reg(2, 0);
                        } else {
                            cpu.set_reg(2, SCE_KERNEL_ERROR_WAIT_TIMEOUT);
                        }
                    } else {
                        cpu.set_reg(2, 0);
                    }
                    SyscallAction::Continue
                }
                0x15B6446B => {
                    if a0 != 0 {
                        let mid = cpu.memory.read_u32(a0);
                        if let Some(lock) = self.lw_mutexes.get_mut(&mid) {
                            *lock = (*lock - (a1 as i32).max(1)).max(0);
                        }
                        self.wake_waiting_lw_mutex(mid);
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
                0x977DE386 | 0x710F61B5 => {
                    let path = cpu.memory.read_cstr(a0, 260);
                    let mod_bytes_opt = match parse_vfs_path(&self.cwd, &path) {
                        VfsPath::Disc(rel) => self.disc_image.as_ref().and_then(|d| {
                            d.lock().ok().and_then(|mut img| {
                                img.locate_entry(&rel).ok().and_then(|e| img.read_entry_all(&e).ok())
                            })
                        }),
                        VfsPath::Memstick(rel) => self.resolve_ms0_fs_path(&rel).and_then(|p| fs::read(p).ok()),
                    };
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
                    let mod_bytes_opt = if let Some(of) = self.open_files.get(&(a0 as i32)) {
                        match &of.source {
                            OpenFileSource::DiscStream { lba, size } => {
                                let lba = *lba;
                                let size = *size;
                                let len = size.min(64 * 1024 * 1024) as usize;
                                self.disc_image.as_ref().and_then(|d| {
                                    d.lock().ok().and_then(|mut img| {
                                        let mut out = vec![0u8; len];
                                        img.read_range_at(lba, size, 0, &mut out).ok().map(|n| {
                                            out.truncate(n);
                                            out
                                        })
                                    })
                                })
                            }
                            OpenFileSource::HostFile(f) => f.try_clone().ok().and_then(|mut c| {
                                let _ = c.seek(SeekFrom::Start(0));
                                let mut out = Vec::new();
                                c.read_to_end(&mut out).ok().map(|_| out)
                            }),
                        }
                    } else {
                        None
                    };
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
                                    hi: 0,
                                    lo: 0,
                                    priority: 32,
                                    started: true,
                                    finished: false,
                                    exit_status: 0,
                                    wakeup_count: 0,
                                    wait: None,
                                    cb_stack: Vec::new(),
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
                0xD1FF982A | 0x2E0911AA | 0xD675EBB8 | 0x644395E2 => {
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
                _ => {
                    self.unknown_nids_hit += 1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "scePower" => match entry.nid {
                0x737486F2 => {
                    if (66..=333).contains(&a1) {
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

            "sceDmac" => match entry.nid {
                // sceDmacMemcpy / sceDmacTryMemcpy(dst, src, size)
                0x617F3FE6 | 0xD97F94D8 => {
                    let size = (a2 as usize).min(4 * 1024 * 1024);
                    if size > 0 {
                        let buf = cpu.memory.read_bytes(a1, size);
                        cpu.memory.write_bytes(a0, &buf);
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

            "sceUtility" => match entry.nid {
                // sceUtilityLoadModule / UnloadModule
                0x2A2B3DE0 | 0xE49BFE92 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xA5DA2406 => {
                    if a1 != 0 {
                        let val = match a0 {
                            8 => 1,
                            9 => 1,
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
                // sceUtilitySavedataInitStart(params)
                0x50C4CD57 => {
                    let res = self.execute_savedata(a0, &mut cpu.memory);
                    self.savedata_status = 2; // PSP_UTILITY_DIALOG_VISIBLE
                    cpu.set_reg(2, res);
                    SyscallAction::Continue
                }
                // sceUtilitySavedataUpdate(drawSpeed)
                0xD4B95FFB => {
                    if self.savedata_status == 2 {
                        self.savedata_status = 3; // PSP_UTILITY_DIALOG_QUIT
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceUtilitySavedataShutdownStart
                0x9790B33C => {
                    self.savedata_status = 0; // PSP_UTILITY_DIALOG_NONE
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceUtilitySavedataGetStatus
                0x8874DBE0 => {
                    cpu.set_reg(2, self.savedata_status);
                    SyscallAction::Continue
                }
                // sceUtilityMsgDialogInitStart / Update / ShutdownStart / GetStatus
                0x2AD8E239 => {
                    self.msg_dialog_status = 2;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x95FC253B => {
                    if self.msg_dialog_status == 2 {
                        self.msg_dialog_status = 3;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x67AF3428 => {
                    self.msg_dialog_status = 0;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x9A1C91D7 => {
                    cpu.set_reg(2, self.msg_dialog_status);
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
                // sceIoOpen / sceIoOpenAsync
                0x109F50BC | 0x89AA9906 => {
                    let path = cpu.memory.read_cstr(a0, 260);
                    let flags = a1;
                    match parse_vfs_path(&self.cwd, &path) {
                        VfsPath::Disc(clean_path) => {
                            let located = self.disc_image.as_ref().and_then(|d| {
                                d.lock().ok().and_then(|mut img| img.locate_entry(&clean_path).ok())
                            });
                            if let Some(entry_meta) = located
                                && !entry_meta.is_dir
                            {
                                let fd = self.alloc_handle() as i32;
                                self.open_files.insert(
                                    fd,
                                    OpenFile {
                                        source: OpenFileSource::DiscStream {
                                            lba: entry_meta.lba,
                                            size: entry_meta.size as u64,
                                        },
                                        cursor: 0,
                                        last_async_result: fd as i64,
                                    },
                                );
                                cpu.set_reg(2, fd as u32);
                                return SyscallAction::Continue;
                            }
                        }
                        VfsPath::Memstick(rel) => {
                            if let Some(host_path) = self.resolve_ms0_fs_path(&rel) {
                                let write_mode = (flags & 0x0002) != 0 || (flags & 0x0003) == 0x0003;
                                let create = (flags & 0x0200) != 0;
                                let trunc = (flags & 0x0400) != 0;
                                let append = (flags & 0x0100) != 0;
                                if create && let Some(parent) = host_path.parent() {
                                    let _ = fs::create_dir_all(parent);
                                }
                                let opened = OpenOptions::new()
                                    .read((flags & 0x0001) != 0 || (flags & 0x0003) == 0 || write_mode)
                                    .write(write_mode || create || trunc || append)
                                    .create(create)
                                    .truncate(trunc)
                                    .append(append)
                                    .open(&host_path);
                                if let Ok(file) = opened {
                                    let fd = self.alloc_handle() as i32;
                                    self.open_files.insert(
                                        fd,
                                        OpenFile {
                                            source: OpenFileSource::HostFile(file),
                                            cursor: 0,
                                            last_async_result: fd as i64,
                                        },
                                    );
                                    cpu.set_reg(2, fd as u32);
                                    return SyscallAction::Continue;
                                }
                            }
                        }
                    }
                    cpu.set_reg(2, 0x8001_0002u32);
                    SyscallAction::Continue
                }
                // sceIoRead / sceIoReadAsync
                0x6A638D83 | 0xA0B5A7C2 => {
                    let fd = a0 as i32;
                    let is_async = entry.nid == 0xA0B5A7C2;
                    if let Some(of) = self.open_files.get_mut(&fd) {
                        let file_len = of.len();
                        let remaining = file_len.saturating_sub(of.cursor) as usize;
                        let req = (a2 as usize).min(remaining);
                        let mut written = 0usize;

                        match &mut of.source {
                            OpenFileSource::DiscStream { lba, size } => {
                                let lba = *lba;
                                let size = *size;
                                if let Some(ref disc_arc) = self.disc_image
                                    && let Ok(mut img) = disc_arc.lock()
                                {
                                    let mut chunk_buf = [0u8; 64 * 1024];
                                    while written < req {
                                        let want = (req - written).min(chunk_buf.len());
                                        let n = img
                                            .read_range_at(
                                                lba,
                                                size,
                                                of.cursor + written as u64,
                                                &mut chunk_buf[..want],
                                            )
                                            .unwrap_or(0);
                                        if n == 0 {
                                            break;
                                        }
                                        cpu.memory
                                            .write_bytes(a1.wrapping_add(written as u32), &chunk_buf[..n]);
                                        written += n;
                                    }
                                }
                            }
                            OpenFileSource::HostFile(file) => {
                                let _ = file.seek(SeekFrom::Start(of.cursor));
                                let mut buf = vec![0u8; req];
                                if let Ok(n) = file.read(&mut buf) {
                                    cpu.memory.write_bytes(a1, &buf[..n]);
                                    written = n;
                                }
                            }
                        }

                        of.cursor = of.cursor.saturating_add(written as u64);
                        of.last_async_result = written as i64;
                        cpu.set_reg(2, if is_async { 0 } else { written as u32 });
                    } else {
                        cpu.set_reg(2, 0x8001_0009u32);
                    }
                    SyscallAction::Continue
                }
                // sceIoWrite / sceIoWriteAsync
                0x42EC03AC | 0x0FACAB19 => {
                    let fd = a0 as i32;
                    let is_async = entry.nid == 0x0FACAB19;
                    if fd == 1 || fd == 2 {
                        let raw = cpu.memory.read_bytes(a1, (a2 as usize).min(512));
                        let msg = String::from_utf8_lossy(&raw);
                        log::info!("[Guest stdout/stderr] {}", msg.trim_end());
                        cpu.set_reg(2, if is_async { 0 } else { a2 });
                    } else if let Some(of) = self.open_files.get_mut(&fd) {
                        let len = (a2 as usize).min(16 * 1024 * 1024);
                        let data = cpu.memory.read_bytes(a1, len);
                        let written = match &mut of.source {
                            OpenFileSource::HostFile(file) => {
                                let _ = file.seek(SeekFrom::Start(of.cursor));
                                file.write(&data).unwrap_or(0)
                            }
                            OpenFileSource::DiscStream { .. } => 0,
                        };
                        of.cursor = of.cursor.saturating_add(written as u64);
                        of.last_async_result = written as i64;
                        cpu.set_reg(2, if is_async { 0 } else { written as u32 });
                    } else {
                        cpu.set_reg(2, 0x8001_0009u32);
                    }
                    SyscallAction::Continue
                }
                // sceIoWaitAsync / sceIoWaitAsyncCB / sceIoPollAsync / sceIoGetAsyncStat
                0xE23EEC33 | 0x35DBD746 | 0x3251EA56 | 0x08BD7374 => {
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
                // sceIoLseek / Lseek32 / LseekAsync / Lseek32Async
                0x27EB27B8 | 0x68963324 | 0x71B19E77 | 0x1B385D8F => {
                    let fd = a0 as i32;
                    let is_64 = matches!(entry.nid, 0x27EB27B8 | 0x71B19E77);
                    let is_async = matches!(entry.nid, 0x71B19E77 | 0x1B385D8F);
                    let (offset, whence) = if is_64 {
                        let off64 = (a2 as u64) | ((a3 as u64) << 32);
                        (off64 as i64, t0)
                    } else {
                        ((a1 as i32) as i64, a2)
                    };
                    if let Some(of) = self.open_files.get_mut(&fd) {
                        let file_len = of.len() as i64;
                        let base = match whence {
                            0 => 0i64,
                            1 => of.cursor as i64,
                            2 => file_len,
                            _ => of.cursor as i64,
                        };
                        let next = (base.saturating_add(offset)).clamp(0, file_len) as u64;
                        of.cursor = next;
                        of.last_async_result = next as i64;
                        if is_async {
                            cpu.set_reg(2, 0);
                        } else {
                            cpu.set_reg(2, next as u32);
                            if is_64 {
                                cpu.set_reg(3, (next >> 32) as u32);
                            }
                        }
                    } else {
                        cpu.set_reg(2, 0x8001_0009u32);
                    }
                    SyscallAction::Continue
                }
                // sceIoClose / sceIoCloseAsync
                0x810C4BC3 | 0xFF5940B6 => {
                    self.open_files.remove(&(a0 as i32));
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceIoMkdir
                0x06A70004 => {
                    let path = cpu.memory.read_cstr(a0, 260);
                    if let VfsPath::Memstick(rel) = parse_vfs_path(&self.cwd, &path)
                        && let Some(hp) = self.resolve_ms0_fs_path(&rel)
                        && fs::create_dir_all(hp).is_ok()
                    {
                        cpu.set_reg(2, 0);
                        return SyscallAction::Continue;
                    }
                    cpu.set_reg(2, 0x8001_000Du32);
                    SyscallAction::Continue
                }
                // sceIoRmdir
                0x1117C65F => {
                    let path = cpu.memory.read_cstr(a0, 260);
                    if let VfsPath::Memstick(rel) = parse_vfs_path(&self.cwd, &path)
                        && let Some(hp) = self.resolve_ms0_fs_path(&rel)
                        && fs::remove_dir_all(hp).is_ok()
                    {
                        cpu.set_reg(2, 0);
                        return SyscallAction::Continue;
                    }
                    cpu.set_reg(2, 0x8001_0002u32);
                    SyscallAction::Continue
                }
                // sceIoRemove
                0xF27A9C51 => {
                    let path = cpu.memory.read_cstr(a0, 260);
                    if let VfsPath::Memstick(rel) = parse_vfs_path(&self.cwd, &path)
                        && let Some(hp) = self.resolve_ms0_fs_path(&rel)
                        && fs::remove_file(hp).is_ok()
                    {
                        cpu.set_reg(2, 0);
                        return SyscallAction::Continue;
                    }
                    cpu.set_reg(2, 0x8001_0002u32);
                    SyscallAction::Continue
                }
                // sceIoRename
                0x779103A0 => {
                    let old_p = cpu.memory.read_cstr(a0, 260);
                    let new_p = cpu.memory.read_cstr(a1, 260);
                    if let (VfsPath::Memstick(r1), VfsPath::Memstick(r2)) =
                        (parse_vfs_path(&self.cwd, &old_p), parse_vfs_path(&self.cwd, &new_p))
                        && let (Some(h1), Some(h2)) = (self.resolve_ms0_fs_path(&r1), self.resolve_ms0_fs_path(&r2))
                        && fs::rename(h1, h2).is_ok()
                    {
                        cpu.set_reg(2, 0);
                        return SyscallAction::Continue;
                    }
                    cpu.set_reg(2, 0x8001_0002u32);
                    SyscallAction::Continue
                }
                // sceIoDevctl (consulta espacio libre en ms0:/)
                0x54F5FB11 => {
                    let dev = cpu.memory.read_cstr(a0, 32);
                    if dev.starts_with("ms") && a1 == 0x0242_5818 && a2 != 0 && a3 >= 4 {
                        let ptr = cpu.memory.read_u32(a2);
                        if ptr != 0 {
                            cpu.memory.write_u32(ptr, 32_768); // totalClusters (1 GiB @ 32KB)
                            cpu.memory.write_u32(ptr.wrapping_add(4), 32_000); // freeClusters
                            cpu.memory.write_u32(ptr.wrapping_add(8), 32_000);
                            cpu.memory.write_u32(ptr.wrapping_add(12), 512); // sectorSize
                            cpu.memory.write_u32(ptr.wrapping_add(16), 64); // sectorCount per cluster
                        }
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceIoDopen
                0xB29DDF9C => {
                    let path = cpu.memory.read_cstr(a0, 260);
                    let entries_opt = match parse_vfs_path(&self.cwd, &path) {
                        VfsPath::Disc(clean_path) => self.disc_image.as_ref().and_then(|d| {
                            d.lock().ok().and_then(|mut img| img.list_dir(&clean_path).ok())
                        }),
                        VfsPath::Memstick(rel) => self.list_ms0_dir(&rel),
                    };
                    if let Some(entries) = entries_opt {
                        let dh = self.alloc_handle() as i32;
                        self.open_dirs.insert(dh, OpenDir { entries, cursor: 0 });
                        cpu.set_reg(2, dh as u32);
                    } else {
                        cpu.set_reg(2, 0x8001_0002u32);
                    }
                    SyscallAction::Continue
                }
                // sceIoDread
                0xE3EB004C => {
                    let dh = a0 as i32;
                    if let Some(dir) = self.open_dirs.get_mut(&dh) {
                        if let Some(item) = dir.entries.get(dir.cursor).cloned() {
                            dir.cursor += 1;
                            if a1 != 0 {
                                write_io_stat(&mut cpu.memory, a1, item.is_dir, item.size as u64);
                                let name_dst = a1.wrapping_add(104);
                                cpu.memory.zero_bytes(name_dst, 256);
                                let name_bytes = item.name.as_bytes();
                                let n = name_bytes.len().min(255);
                                cpu.memory.write_bytes(name_dst, &name_bytes[..n]);
                            }
                            cpu.set_reg(2, 1);
                        } else {
                            cpu.set_reg(2, 0);
                        }
                    } else {
                        cpu.set_reg(2, 0x8001_0009u32);
                    }
                    SyscallAction::Continue
                }
                // sceIoDclose
                0xEB092469 => {
                    self.open_dirs.remove(&(a0 as i32));
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceIoChdir
                0x55F4717D => {
                    let path = cpu.memory.read_cstr(a0, 260);
                    self.cwd = match parse_vfs_path(&self.cwd, &path) {
                        VfsPath::Memstick(rel) => format!("ms0:/{rel}"),
                        VfsPath::Disc(rel) => rel,
                    };
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceIoGetstat
                0xACE946E8 => {
                    let path = cpu.memory.read_cstr(a0, 260);
                    match parse_vfs_path(&self.cwd, &path) {
                        VfsPath::Disc(clean_path) => {
                            let located = self.disc_image.as_ref().and_then(|d| {
                                d.lock().ok().and_then(|mut img| img.locate_entry(&clean_path).ok())
                            });
                            if let Some(meta) = located {
                                if a1 != 0 {
                                    write_io_stat(&mut cpu.memory, a1, meta.is_dir, meta.size as u64);
                                }
                                cpu.set_reg(2, 0);
                                return SyscallAction::Continue;
                            }
                        }
                        VfsPath::Memstick(rel) => {
                            if let Some(hp) = self.resolve_ms0_fs_path(&rel)
                                && let Ok(meta) = fs::metadata(hp)
                            {
                                if a1 != 0 {
                                    write_io_stat(&mut cpu.memory, a1, meta.is_dir(), meta.len());
                                }
                                cpu.set_reg(2, 0);
                                return SyscallAction::Continue;
                            }
                        }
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

            "sceUmdUser" => match entry.nid {
                0x46EBB729 => {
                    cpu.set_reg(2, if self.disc_image.is_some() { 1 } else { 0 });
                    SyscallAction::Continue
                }
                0xC6183D47 => {
                    self.umd_activated = true;
                    if let Some(cb_id) = self.umd_callback_id
                        && let Some(cb) = self.callbacks.get_mut(&cb_id)
                    {
                        cb.notify_count += 1;
                        cb.notify_arg = 0x32;
                        cb.pending = true;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xE83742BA => {
                    self.umd_activated = false;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x6B4A146C => {
                    let stat = if self.disc_image.is_none() {
                        0x01
                    } else if self.umd_activated {
                        0x02 | 0x10 | 0x20
                    } else {
                        0x02 | 0x10
                    };
                    cpu.set_reg(2, stat);
                    SyscallAction::Continue
                }
                0x8EF08FCE | 0x56202973 | 0x4A9E5E29 => {
                    self.umd_activated = true;
                    cpu.set_reg(2, 0);
                    if entry.nid == 0x4A9E5E29 {
                        let _ = self.dispatch_next_callback_on_active(cpu, 0);
                    }
                    SyscallAction::Continue
                }
                0x6AF9B50A | 0x20628E6F | 0x899B5E22 | 0xCBE9F02A => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xAEE7404D => {
                    self.umd_callback_id = Some(a0);
                    if self.umd_activated
                        && let Some(cb) = self.callbacks.get_mut(&a0)
                    {
                        cb.notify_count += 1;
                        cb.notify_arg = 0x32;
                        cb.pending = true;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xBD2BDE07 => {
                    if self.umd_callback_id == Some(a0) || a0 == 0 {
                        self.umd_callback_id = None;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x340B7686 => {
                    if a0 != 0 {
                        cpu.memory.write_u32(a0, 8);
                        cpu.memory.write_u32(a0.wrapping_add(4), 0x10);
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

            "sceGe_user" => match entry.nid {
                // sceGeEdramGetAddr
                0xE47E40E4 => {
                    cpu.set_reg(2, VRAM_BASE);
                    SyscallAction::Continue
                }
                // sceGeEdramGetSize
                0x1F6752AD => {
                    cpu.set_reg(2, VRAM_SIZE as u32);
                    SyscallAction::Continue
                }
                // sceGeEdramSetAddrTranslation
                0xB77905EA => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceGeListEnQueue / sceGeListEnQueueHead
                0xAB49E76A | 0x1C0D95A6 => {
                    let id = self.ge.enqueue_list(
                        a0,
                        a1,
                        a2 as i32,
                        entry.nid == 0x1C0D95A6,
                        &mut cpu.memory,
                    );
                    cpu.set_reg(2, id as u32);
                    self.flush_ge_callbacks(cpu);
                    SyscallAction::Continue
                }
                // sceGeListUpdateStallAddr
                0xE0D68148 => {
                    let res = self.ge.update_stall_addr(a0 as i32, a1, &mut cpu.memory);
                    cpu.set_reg(2, res as u32);
                    self.flush_ge_callbacks(cpu);
                    SyscallAction::Continue
                }
                // sceGeListDeQueue
                0x5FB86AB0 => {
                    let res = self.ge.dequeue_list(a0 as i32);
                    cpu.set_reg(2, res as u32);
                    SyscallAction::Continue
                }
                // sceGeListSync
                0x03444EB4 => {
                    let st = self.ge.list_sync(a0 as i32, a1 as i32, &mut cpu.memory);
                    cpu.set_reg(2, st as u32);
                    SyscallAction::Continue
                }
                // sceGeDrawSync
                0xB287BD61 => {
                    let st = self.ge.draw_sync(a0 as i32, &mut cpu.memory);
                    cpu.set_reg(2, st as u32);
                    self.flush_ge_callbacks(cpu);
                    SyscallAction::Continue
                }
                // sceGeSetCallback
                0xA4FC06A4 => {
                    let cb = if a0 != 0 {
                        GeCallbacks {
                            signal_func: cpu.memory.read_u32(a0),
                            signal_arg: cpu.memory.read_u32(a0.wrapping_add(4)),
                            finish_func: cpu.memory.read_u32(a0.wrapping_add(8)),
                            finish_arg: cpu.memory.read_u32(a0.wrapping_add(12)),
                        }
                    } else {
                        GeCallbacks::default()
                    };
                    let id = self.ge.register_callback(cb);
                    cpu.set_reg(2, id as u32);
                    SyscallAction::Continue
                }
                // sceGeUnsetCallback
                0x05DB22CE => {
                    self.ge.unregister_callback(a0 as i32);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceGeGetCmd
                0xDC93CFEF => {
                    let reg = self.ge.regs.get((a0 as usize) & 0xFF).copied().unwrap_or(0);
                    cpu.set_reg(2, reg);
                    SyscallAction::Continue
                }
                // sceGeGetMtx
                0x57C8945B => {
                    if a1 != 0 {
                        let mtx = match a0 {
                            2 => Some(&self.ge.world_mtx),
                            3 => Some(&self.ge.view_mtx),
                            4 => Some(&self.ge.proj_mtx),
                            _ => None,
                        };
                        if let Some(m) = mtx {
                            for (i, &val) in m.iter().enumerate() {
                                cpu.memory.write_u32(a1.wrapping_add((i * 4) as u32), val.to_bits());
                            }
                        }
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceGeSaveContext / RestoreContext / Break / Continue
                0x438A385A | 0x0BF608FB | 0xB448EC0D | 0x4C06E472 => {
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

    fn ensure_cb_trampoline(&mut self, memory: &mut MemoryBus) -> u32 {
        if self.cb_trampoline_addr == 0 {
            let addr = self.alloc_raw(16);
            if addr != 0 {
                memory.write_u32(addr, ((CALLBACK_RETURN_SYSCALL & 0x000F_FFFF) << 6) | 0x0C);
                memory.write_u32(addr.wrapping_add(4), 0);
                self.cb_trampoline_addr = addr;
            }
        }
        self.cb_trampoline_addr
    }

    fn dispatch_next_callback_on_active(&mut self, cpu: &mut CpuCore, resume_v0: u32) -> bool {
        let target_cb_id = self
            .callbacks
            .iter()
            .find(|(_, cb)| cb.thread_id == self.active_thread_id && cb.pending && cb.func_addr != 0)
            .map(|(id, _)| *id);
        let Some(cb_id) = target_cb_id else {
            return false;
        };
        let Some(cb) = self.callbacks.get_mut(&cb_id) else {
            return false;
        };
        cb.pending = false;
        let count = cb.notify_count;
        let arg = cb.notify_arg;
        cb.notify_count = 0;
        let func = cb.func_addr;
        let common = cb.common_arg;
        let gp = cb.gp;

        let tramp = self.ensure_cb_trampoline(&mut cpu.memory);
        if tramp == 0 {
            return false;
        }
        if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
            th.cb_stack.push(SavedCallbackFrame {
                regs: cpu.regs,
                pc: cpu.pc,
                hi: cpu.hi,
                lo: cpu.lo,
                resume_v0,
            });
            cpu.regs[4] = count as u32;
            cpu.regs[5] = arg as u32;
            cpu.regs[6] = common;
            cpu.regs[28] = gp;
            cpu.regs[31] = tramp;
            cpu.pc = func;
            cpu.clear_pending_branch();
            return true;
        }
        false
    }

    fn flush_ge_callbacks(&mut self, cpu: &mut CpuCore) {
        if let Some((func, arg, id_val)) = self.ge.pending_callbacks.pop()
            && func != 0
        {
            let tramp = self.ensure_cb_trampoline(&mut cpu.memory);
            if tramp != 0
                && let Some(th) = self.threads.get_mut(&self.active_thread_id)
            {
                let resume_v0 = cpu.regs[2];
                th.cb_stack.push(SavedCallbackFrame {
                    regs: cpu.regs,
                    pc: cpu.pc,
                    hi: cpu.hi,
                    lo: cpu.lo,
                    resume_v0,
                });
                cpu.regs[4] = id_val as u32;
                cpu.regs[5] = arg;
                cpu.regs[31] = tramp;
                cpu.pc = func;
                cpu.clear_pending_branch();
            }
        }
    }

    fn wake_timed_threads(&mut self, now_us: u64, memory: &mut MemoryBus) {
        let mut to_wake = Vec::new();
        for (&tid, th) in &self.threads {
            if th.finished || !th.started {
                continue;
            }
            match &th.wait {
                Some(ThreadWait::Delay { wake_at_us }) if now_us >= *wake_at_us => {
                    to_wake.push((tid, 0u32));
                }
                Some(ThreadWait::Semaphore { timeout_us: Some(t), .. }) if now_us >= *t => {
                    to_wake.push((tid, SCE_KERNEL_ERROR_WAIT_TIMEOUT));
                }
                Some(ThreadWait::EventFlag { timeout_us: Some(t), .. }) if now_us >= *t => {
                    to_wake.push((tid, SCE_KERNEL_ERROR_WAIT_TIMEOUT));
                }
                Some(ThreadWait::LwMutex { timeout_us: Some(t), .. }) if now_us >= *t => {
                    to_wake.push((tid, SCE_KERNEL_ERROR_WAIT_TIMEOUT));
                }
                Some(ThreadWait::ThreadEnd { timeout_us: Some(t), .. }) if now_us >= *t => {
                    to_wake.push((tid, SCE_KERNEL_ERROR_WAIT_TIMEOUT));
                }
                _ => {}
            }
        }
        let _ = memory;
        for (tid, code) in to_wake {
            if let Some(th) = self.threads.get_mut(&tid) {
                th.wait = None;
                th.regs[2] = code;
                if tid != self.active_thread_id && !self.thread_queue.contains(&tid) {
                    self.thread_queue.push(tid);
                }
            }
        }
    }

    fn wake_waiting_semaphores(&mut self, sema_id: u32) {
        let waiting: Vec<(u32, i32)> = self
            .threads
            .iter()
            .filter_map(|(&tid, th)| match th.wait {
                Some(ThreadWait::Semaphore { id, need, .. }) if id == sema_id => Some((tid, need)),
                _ => None,
            })
            .collect();

        for (tid, need) in waiting {
            let ok = if let Some(s) = self.semaphores.get_mut(&sema_id)
                && s.count >= need
            {
                s.count -= need;
                true
            } else {
                false
            };
            if ok && let Some(th) = self.threads.get_mut(&tid) {
                th.wait = None;
                th.regs[2] = 0;
                if tid != self.active_thread_id && !self.thread_queue.contains(&tid) {
                    self.thread_queue.push(tid);
                }
            }
        }
    }

    fn wake_waiting_event_flags(&mut self, ef_id: u32, memory: &mut MemoryBus) {
        let waiting: Vec<(u32, u32, u32, u32)> = self
            .threads
            .iter()
            .filter_map(|(&tid, th)| match th.wait {
                Some(ThreadWait::EventFlag {
                    id,
                    pattern,
                    mode,
                    out_bits_addr,
                    ..
                }) if id == ef_id => Some((tid, pattern, mode, out_bits_addr)),
                _ => None,
            })
            .collect();

        for (tid, pattern, mode, out_addr) in waiting {
            let matched = if let Some(bits) = self.event_flags.get_mut(&ef_id) {
                if check_event_flag_match(*bits, pattern, mode) {
                    if out_addr != 0 {
                        memory.write_u32(out_addr, *bits);
                    }
                    apply_event_flag_clear(bits, pattern, mode);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if matched && let Some(th) = self.threads.get_mut(&tid) {
                th.wait = None;
                th.regs[2] = 0;
                if tid != self.active_thread_id && !self.thread_queue.contains(&tid) {
                    self.thread_queue.push(tid);
                }
            }
        }
    }

    fn wake_waiting_lw_mutex(&mut self, mutex_id: u32) {
        let count = self.lw_mutexes.get(&mutex_id).copied().unwrap_or(0);
        if count != 0 {
            return;
        }
        let waiter = self.threads.iter().find_map(|(&tid, th)| match th.wait {
            Some(ThreadWait::LwMutex { id, count: req, .. }) if id == mutex_id => Some((tid, req)),
            _ => None,
        });
        if let Some((tid, req)) = waiter {
            self.lw_mutexes.insert(mutex_id, req);
            if let Some(th) = self.threads.get_mut(&tid) {
                th.wait = None;
                th.regs[2] = 0;
                if tid != self.active_thread_id && !self.thread_queue.contains(&tid) {
                    self.thread_queue.push(tid);
                }
            }
        }
    }

    fn wake_waiting_thread_end(&mut self, ended_id: u32, _exit_code: i32) {
        let waiters: Vec<u32> = self
            .threads
            .iter()
            .filter_map(|(&tid, th)| match th.wait {
                Some(ThreadWait::ThreadEnd { target_thid, .. }) if target_thid == ended_id => Some(tid),
                _ => None,
            })
            .collect();
        for tid in waiters {
            if let Some(th) = self.threads.get_mut(&tid) {
                th.wait = None;
                th.regs[2] = 0;
                if tid != self.active_thread_id && !self.thread_queue.contains(&tid) {
                    self.thread_queue.push(tid);
                }
            }
        }
    }

    fn switch_to_runnable_thread(&mut self, cpu: &mut CpuCore) -> bool {
        if let Some(curr) = self.threads.get_mut(&self.active_thread_id) {
            curr.regs = cpu.regs;
            curr.pc = cpu.pc;
            curr.hi = cpu.hi;
            curr.lo = cpu.lo;
        }

        // Selecciona el hilo ejecutable con mayor prioridad (menor valor numérico PSP)
        let mut best_idx: Option<(usize, i32, u32)> = None;
        let mut alive_queue = Vec::with_capacity(self.thread_queue.len());
        for &tid in &self.thread_queue {
            if let Some(th) = self.threads.get(&tid)
                && !th.finished
            {
                if th.started && th.wait.is_none() {
                    let cand = (alive_queue.len(), th.priority, tid);
                    if best_idx.map(|b| cand.1 < b.1).unwrap_or(true) {
                        best_idx = Some(cand);
                    }
                }
                alive_queue.push(tid);
            }
        }
        self.thread_queue = alive_queue;

        if let Some((idx, _, next_id)) = best_idx {
            self.thread_queue.remove(idx);
            if let Some(curr) = self.threads.get(&self.active_thread_id)
                && !curr.finished
                && curr.wait.is_none()
                && !self.thread_queue.contains(&self.active_thread_id)
            {
                self.thread_queue.push(self.active_thread_id);
            }

            if let Some(next) = self.threads.get(&next_id) {
                self.active_thread_id = next_id;
                cpu.regs = next.regs;
                cpu.pc = next.pc;
                cpu.hi = next.hi;
                cpu.lo = next.lo;
                cpu.clear_pending_branch();
                return true;
            }
        }

        // Si no hay otro hilo en cola pero el hilo actual sigue listo, continúa el actual
        self.threads
            .get(&self.active_thread_id)
            .map(|t| t.started && !t.finished && t.wait.is_none())
            .unwrap_or(false)
    }

    fn resolve_ms0_fs_path(&self, rel: &str) -> Option<PathBuf> {
        let mut p = self.ms0_root.clone();
        for seg in rel.split(['/', '\\']) {
            if seg.is_empty() || seg == "." || seg == ".." {
                continue;
            }
            p.push(seg);
        }
        Some(p)
    }

    fn list_ms0_dir(&self, rel: &str) -> Option<Vec<IsoEntry>> {
        let dir = self.resolve_ms0_fs_path(rel)?;
        let rd = fs::read_dir(dir).ok()?;
        let mut out = Vec::new();
        for item in rd.flatten() {
            let name = item.file_name().to_string_lossy().to_string();
            let meta = item.metadata().ok();
            out.push(IsoEntry {
                name,
                lba: 0,
                size: meta.as_ref().map(|m| m.len() as u32).unwrap_or(0),
                is_dir: meta.map(|m| m.is_dir()).unwrap_or(false),
            });
        }
        Some(out)
    }

    /// Ejecuta la operación real de `SceUtilitySavedataParam` sobre `<ms0_root>/PSP/SAVEDATA/`.
    fn execute_savedata(&self, params_addr: u32, memory: &mut MemoryBus) -> u32 {
        if params_addr == 0 {
            return 0x8011_0301;
        }
        let mode = memory.read_u32(params_addr.wrapping_add(0x30));
        let game_name = sanitize_name(&memory.read_cstr(params_addr.wrapping_add(0x3C), 13));
        let save_name = sanitize_name(&memory.read_cstr(params_addr.wrapping_add(0x49), 20));
        let raw_file_name = sanitize_name(&memory.read_cstr(params_addr.wrapping_add(0x64), 13));
        let file_name = if raw_file_name.is_empty() {
            "DATA.BIN".to_string()
        } else {
            raw_file_name
        };
        let data_buf = memory.read_u32(params_addr.wrapping_add(0x74));
        let data_buf_size = memory.read_u32(params_addr.wrapping_add(0x78)) as usize;
        let data_size = memory.read_u32(params_addr.wrapping_add(0x7C)) as usize;

        let dir_name = format!("{game_name}{save_name}");
        let save_dir = self.ms0_root.join("PSP").join("SAVEDATA").join(&dir_name);
        let save_file = save_dir.join(&file_name);

        let result_code: u32 = match mode {
            // AUTOLOAD (0) | LOAD (2) | LISTLOAD (4) | READDATA (14) | READSECURE (21)
            0 | 2 | 4 | 14 | 21 => {
                if let Ok(bytes) = fs::read(&save_file) {
                    let copy_len = bytes.len().min(data_buf_size);
                    if data_buf != 0 && copy_len > 0 {
                        memory.write_bytes(data_buf, &bytes[..copy_len]);
                    }
                    memory.write_u32(params_addr.wrapping_add(0x7C), copy_len as u32);
                    0
                } else {
                    SCE_UTILITY_SAVEDATA_ERROR_LOAD_NO_DATA
                }
            }
            // AUTOSAVE (1) | SAVE (3) | LISTSAVE (5) | MAKEDATA (13) | WRITEDATA (15) | WRITESECURE (22) | MAKEDATASECURE (23)
            1 | 3 | 5 | 13 | 15 | 22 | 23 => {
                if fs::create_dir_all(&save_dir).is_ok() {
                    let write_len = data_size.min(data_buf_size).min(16 * 1024 * 1024);
                    let payload = if data_buf != 0 && write_len > 0 {
                        memory.read_bytes(data_buf, write_len)
                    } else {
                        Vec::new()
                    };
                    if fs::write(&save_file, &payload).is_ok() {
                        0
                    } else {
                        0x8011_0383
                    }
                } else {
                    0x8011_0383
                }
            }
            // DELETE (7) | AUTODELETE (9) | SINGLEDELETE (10) | ERASE (20) | ERASESECURE (18)
            6 | 7 | 9 | 10 | 18 | 20 => {
                if save_dir.exists() && fs::remove_dir_all(&save_dir).is_ok() {
                    0
                } else {
                    SCE_UTILITY_SAVEDATA_ERROR_DELETE_NO_DATA
                }
            }
            // SIZES (8) | LIST (11) | FILES (12)
            _ => 0,
        };

        // Escribir `base.result` en offset +0x1C de SceUtilitySavedataParam
        memory.write_u32(params_addr.wrapping_add(0x1C), result_code);
        0
    }
}

fn check_event_flag_match(current: u32, pattern: u32, mode: u32) -> bool {
    if (mode & 0x01) != 0 {
        (current & pattern) != 0
    } else {
        (current & pattern) == pattern
    }
}

fn apply_event_flag_clear(bits: &mut u32, pattern: u32, mode: u32) {
    if (mode & 0x10) != 0 {
        *bits = 0;
    } else if (mode & 0x20) != 0 {
        *bits &= !pattern;
    }
}

fn sanitize_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || *c == '.')
        .collect()
}

fn parse_vfs_path(cwd: &str, raw_path: &str) -> VfsPath {
    let trimmed = raw_path.trim();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("ms0:/")
        .or_else(|| lower.strip_prefix("fatms0:/"))
        .or_else(|| lower.strip_prefix("ms0:"))
        .or_else(|| lower.strip_prefix("fatms0:"))
    {
        let start = trimmed.len() - rest.len();
        return VfsPath::Memstick(normalize_rel(&trimmed[start..]));
    }
    if lower.starts_with("disc0:") || lower.starts_with("umd0:") {
        return VfsPath::Disc(resolve_disc_path("", trimmed));
    }
    if cwd.to_ascii_lowercase().starts_with("ms0:") {
        let base_ms0 = cwd.strip_prefix("ms0:/").unwrap_or("");
        return VfsPath::Memstick(resolve_disc_path(base_ms0, trimmed));
    }
    VfsPath::Disc(resolve_disc_path(cwd, trimmed))
}

fn normalize_rel(raw: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for seg in raw.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            p => stack.push(p),
        }
    }
    stack.join("/")
}

fn resolve_disc_path(cwd: &str, raw_path: &str) -> String {
    let trimmed = raw_path.trim();
    let has_device = trimmed.contains(":/") || trimmed.starts_with('/');
    let stripped = trimmed
        .strip_prefix("disc0:/")
        .or_else(|| trimmed.strip_prefix("umd0:/"))
        .or_else(|| trimmed.strip_prefix("disc0:"))
        .or_else(|| trimmed.strip_prefix("umd0:"))
        .unwrap_or(trimmed);

    let mut stack: Vec<&str> = if has_device || cwd.is_empty() {
        Vec::new()
    } else {
        cwd.split(['/', '\\']).filter(|s| !s.is_empty()).collect()
    };

    for seg in stripped.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            part => stack.push(part),
        }
    }
    stack.join("/")
}

fn write_io_stat(memory: &mut MemoryBus, addr: u32, is_dir: bool, size: u64) {
    memory.zero_bytes(addr, 104);
    let mode = if is_dir { 0x11FFu32 } else { 0x21FFu32 };
    let attr = if is_dir { 0x10u32 } else { 0x20u32 };
    memory.write_u32(addr, mode);
    memory.write_u32(addr.wrapping_add(4), attr);
    memory.write_u32(addr.wrapping_add(8), size as u32);
    memory.write_u32(addr.wrapping_add(12), (size >> 32) as u32);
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
    fn hle_real_semaphore_eventflag_and_callback_execution() {
        let mut cpu = CpuCore::new();
        let mut hle = HleState::new();

        // Código de callback en USER_MEMORY_BASE + 0x400: escribe $a0 + $a1 en scratchpad y vuelve
        let cb_fn = USER_MEMORY_BASE + 0x400;
        cpu.load_program(
            cb_fn,
            &[
                0x3C08_0001, // lui $t0, 0x0001 (scratchpad)
                0x0085_4821, // addu $t1, $a0, $a1
                0xAD09_0000, // sw $t1, 0($t0)
                0x03E0_0008, // jr $ra
                0x0000_0000, // nop
            ],
        );

        let cb_create = hle.register_stub("ThreadManForUser".into(), 0xE81CAF8F, USER_MEMORY_BASE);
        let cb_notify = hle.register_stub("ThreadManForUser".into(), 0xC11BA8C4, USER_MEMORY_BASE + 8);
        let cb_check = hle.register_stub("ThreadManForUser".into(), 0x349D6D6C, USER_MEMORY_BASE + 16);
        let sema_create = hle.register_stub("ThreadManForUser".into(), 0xD6DA4BA1, USER_MEMORY_BASE + 24);
        let sema_poll = hle.register_stub("ThreadManForUser".into(), 0x58B1F937, USER_MEMORY_BASE + 32);
        let sema_signal = hle.register_stub("ThreadManForUser".into(), 0x3F53E640, USER_MEMORY_BASE + 40);

        // Poll de semáforo vacío debe fallar con WAIT_TIMEOUT
        cpu.regs[6] = 0; // initCount = 0
        cpu.regs[7] = 2; // maxCount = 2
        hle.dispatch_syscall(sema_create, &mut cpu, 0, 128, 128);
        let sid = cpu.regs[2];

        cpu.regs[4] = sid;
        cpu.regs[5] = 1;
        hle.dispatch_syscall(sema_poll, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], SCE_KERNEL_ERROR_WAIT_TIMEOUT);

        cpu.regs[4] = sid;
        cpu.regs[5] = 1;
        hle.dispatch_syscall(sema_signal, &mut cpu, 0, 128, 128);
        cpu.regs[4] = sid;
        cpu.regs[5] = 1;
        hle.dispatch_syscall(sema_poll, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 0);

        // Registrar callback, notificar con arg=42 y ejecutarlo vía sceKernelCheckCallback
        cpu.pc = USER_MEMORY_BASE + 0x100;
        cpu.regs[5] = cb_fn;
        cpu.regs[6] = 0;
        hle.dispatch_syscall(cb_create, &mut cpu, 0, 128, 128);
        let cbid = cpu.regs[2];

        cpu.regs[4] = cbid;
        cpu.regs[5] = 42;
        hle.dispatch_syscall(cb_notify, &mut cpu, 0, 128, 128);

        hle.dispatch_syscall(cb_check, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.pc, cb_fn);

        for _ in 0..16 {
            match cpu.step_with_syscall() {
                crate::cpu::CpuStepOutcome::Syscall(c) => {
                    hle.dispatch_syscall(c, &mut cpu, 0, 128, 128);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(cpu.pc, USER_MEMORY_BASE + 0x100);
        assert_eq!(cpu.regs[2], 1);
        assert_eq!(cpu.memory.read_u32(0x0001_0000), 43); // count(1) + arg(42)
    }

    #[test]
    fn hle_ms0_file_io_and_utility_savedata_persist() {
        let tmp_ms0 = std::env::temp_dir().join("nova_ms0_savedata_test");
        let _ = fs::remove_dir_all(&tmp_ms0);

        let mut cpu = CpuCore::new();
        let mut hle = HleState::new();
        hle.set_ms0_root(tmp_ms0.clone());

        let io_open = hle.register_stub("IoFileMgrForUser".into(), 0x109F50BC, USER_MEMORY_BASE);
        let io_write = hle.register_stub("IoFileMgrForUser".into(), 0x42EC03AC, USER_MEMORY_BASE + 8);
        let io_close = hle.register_stub("IoFileMgrForUser".into(), 0x810C4BC3, USER_MEMORY_BASE + 16);
        let sv_init = hle.register_stub("sceUtility".into(), 0x50C4CD57, USER_MEMORY_BASE + 24);
        let sv_stat = hle.register_stub("sceUtility".into(), 0x8874DBE0, USER_MEMORY_BASE + 32);
        let sv_upd = hle.register_stub("sceUtility".into(), 0xD4B95FFB, USER_MEMORY_BASE + 40);
        let sv_shut = hle.register_stub("sceUtility".into(), 0x9790B33C, USER_MEMORY_BASE + 48);

        // Escribir y leer archivo en ms0:/
        let path_ptr = USER_MEMORY_BASE + 0x1000;
        let data_ptr = USER_MEMORY_BASE + 0x1200;
        cpu.memory.write_bytes(path_ptr, b"ms0:/test.bin\0");
        cpu.memory.write_bytes(data_ptr, b"SAVE_OK");
        cpu.regs[4] = path_ptr;
        cpu.regs[5] = 0x0602; // WRONLY | CREAT | TRUNC
        hle.dispatch_syscall(io_open, &mut cpu, 0, 128, 128);
        let fd = cpu.regs[2];
        assert!((fd as i32) > 0);
        cpu.regs[4] = fd;
        cpu.regs[5] = data_ptr;
        cpu.regs[6] = 7;
        hle.dispatch_syscall(io_write, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 7);
        cpu.regs[4] = fd;
        hle.dispatch_syscall(io_close, &mut cpu, 0, 128, 128);

        // Savedata SAVE + LOAD
        let params = USER_MEMORY_BASE + 0x2000;
        cpu.memory.zero_bytes(params, 0x100);
        cpu.memory.write_u32(params + 0x30, 1); // AUTOSAVE
        cpu.memory.write_bytes(params + 0x3C, b"NOVA00001\0");
        cpu.memory.write_bytes(params + 0x49, b"SLOT0\0");
        cpu.memory.write_bytes(params + 0x64, b"GAME.DAT\0");
        cpu.memory.write_u32(params + 0x74, data_ptr);
        cpu.memory.write_u32(params + 0x78, 64);
        cpu.memory.write_u32(params + 0x7C, 7);

        cpu.regs[4] = params;
        hle.dispatch_syscall(sv_init, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.memory.read_u32(params + 0x1C), 0);
        hle.dispatch_syscall(sv_stat, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 2);
        hle.dispatch_syscall(sv_upd, &mut cpu, 0, 128, 128);
        hle.dispatch_syscall(sv_stat, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 3);
        hle.dispatch_syscall(sv_shut, &mut cpu, 0, 128, 128);

        let load_buf = USER_MEMORY_BASE + 0x3000;
        cpu.memory.write_u32(params + 0x30, 0); // AUTOLOAD
        cpu.memory.write_u32(params + 0x74, load_buf);
        cpu.memory.write_u32(params + 0x7C, 0);
        cpu.regs[4] = params;
        hle.dispatch_syscall(sv_init, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.memory.read_u32(params + 0x1C), 0);
        assert_eq!(cpu.memory.read_u32(params + 0x7C), 7);
        assert_eq!(cpu.memory.read_bytes(load_buf, 7), b"SAVE_OK");

        let _ = fs::remove_dir_all(&tmp_ms0);
    }

    #[test]
    fn hle_delay_thread_wakes_on_frame_tick() {
        let mut cpu = CpuCore::new();
        let mut hle = HleState::new();
        let delay_id = hle.register_stub("ThreadManForUser".into(), 0xCEADEB47, USER_MEMORY_BASE);

        cpu.regs[4] = 20_000; // 20 ms
        let act = hle.dispatch_syscall(delay_id, &mut cpu, 0, 128, 128);
        assert_eq!(act, SyscallAction::YieldFrame);
        assert!(hle.is_active_thread_waiting());

        // Avanzar ciclos virtuales equivalentes a ~30 ms y despachar tick
        cpu.advance_idle_cycles(333 * 30_000);
        hle.on_frame_tick(&mut cpu);
        assert!(!hle.is_active_thread_waiting());
    }

    #[test]
    fn hle_umd_and_streaming_disc_io_work_together() {
        let mut iso = vec![0u8; 24 * 2048];
        let pvd = &mut iso[16 * 2048..17 * 2048];
        pvd[0] = 0x01;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[158..162].copy_from_slice(&18u32.to_le_bytes());
        pvd[166..170].copy_from_slice(&2048u32.to_le_bytes());

        let write_rec = |buf: &mut Vec<u8>, lba: u32, size: u32, is_dir: bool, name: &[u8]| {
            let mut rec_len = 33 + name.len();
            if rec_len % 2 != 0 {
                rec_len += 1;
            }
            let start = buf.len();
            buf.resize(start + rec_len, 0);
            buf[start] = rec_len as u8;
            buf[start + 2..start + 6].copy_from_slice(&lba.to_le_bytes());
            buf[start + 10..start + 14].copy_from_slice(&size.to_le_bytes());
            buf[start + 25] = if is_dir { 0x02 } else { 0x00 };
            buf[start + 32] = name.len() as u8;
            buf[start + 33..start + 33 + name.len()].copy_from_slice(name);
        };

        let mut root_dir = Vec::new();
        write_rec(&mut root_dir, 18, 2048, true, &[0]);
        write_rec(&mut root_dir, 19, 2048, true, b"USRDIR");
        iso[18 * 2048..18 * 2048 + root_dir.len()].copy_from_slice(&root_dir);

        let mut usr_dir = Vec::new();
        write_rec(&mut usr_dir, 19, 2048, true, &[0]);
        write_rec(&mut usr_dir, 20, 12, false, b"HELLO.BIN;1");
        iso[19 * 2048..19 * 2048 + usr_dir.len()].copy_from_slice(&usr_dir);
        iso[20 * 2048..20 * 2048 + 12].copy_from_slice(b"HELLO_DISC0!");

        let tmp_iso = std::env::temp_dir().join("nova_hle_umd_stream_test.iso");
        fs::write(&tmp_iso, &iso).expect("write temp iso");
        let f = File::open(&tmp_iso).expect("open temp iso");

        let mut cpu = CpuCore::new();
        let mut hle = HleState::new();
        hle.set_disc_file(Some(f));

        let umd_check = hle.register_stub("sceUmdUser".into(), 0x46EBB729, USER_MEMORY_BASE);
        let umd_act = hle.register_stub("sceUmdUser".into(), 0xC6183D47, USER_MEMORY_BASE + 8);
        let umd_stat = hle.register_stub("sceUmdUser".into(), 0x6B4A146C, USER_MEMORY_BASE + 16);
        let io_open = hle.register_stub("IoFileMgrForUser".into(), 0x109F50BC, USER_MEMORY_BASE + 24);
        let io_read = hle.register_stub("IoFileMgrForUser".into(), 0x6A638D83, USER_MEMORY_BASE + 32);

        hle.dispatch_syscall(umd_check, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 1);
        hle.dispatch_syscall(umd_act, &mut cpu, 0, 128, 128);
        hle.dispatch_syscall(umd_stat, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 0x32);

        let p_addr = USER_MEMORY_BASE + 0x1000;
        let out_addr = USER_MEMORY_BASE + 0x1200;
        cpu.memory.write_bytes(p_addr, b"disc0:/USRDIR/HELLO.BIN\0");
        cpu.regs[4] = p_addr;
        cpu.regs[5] = 1;
        hle.dispatch_syscall(io_open, &mut cpu, 0, 128, 128);
        let fd = cpu.regs[2];
        assert!((fd as i32) > 0);
        cpu.regs[4] = fd;
        cpu.regs[5] = out_addr;
        cpu.regs[6] = 12;
        hle.dispatch_syscall(io_read, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 12);
        assert_eq!(cpu.memory.read_bytes(out_addr, 12), b"HELLO_DISC0!");

        let _ = fs::remove_file(&tmp_iso);
    }
}
