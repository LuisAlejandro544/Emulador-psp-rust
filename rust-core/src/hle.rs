//! Subsistema HLE (High-Level Emulation) y despachador de `SYSCALL` para ejecutables comerciales y PRX.
//! Módulos soportados:
//! - `sceDisplay` / `sceCtrl`: framebuffer, Hcount/VBlank, botones digitales y stick analógico desde Android.
//! - `ThreadManForUser`: planificador real de hilos con preempción por quantum, `Mutex`, `LwMutex`,
//!   `MsgPipe`, `Vpl`, `Fpl`, `Semaphore`, `EventFlag`, `Delay`, `Sleep`, `WaitThreadEnd` y callbacks MIPS.
//! - `SysMemUserForUser` / `UtilsForUser` / `LoadExecForUser` / `sceDmac`: heap con liberación real, caché, RNG y DMA.
//! - `IoFileMgrForUser` / `sceUmdUser` / `sceUtility`: streaming ISO/CSO (`disc0:/`), `ms0:/`, `Savedata` y `Osk`.
//! - `sceGe_user` / `ModuleMgrForUser` / `sceRtc` / `InterruptManagerForUser` / `semaphore` (Kirk CMD).
//! - Audio y códecs comerciales: `sceAudio` (`SRC` + bloqueo), `sceSasCore` (VAG ADPCM), `sceAtrac3plus`, `sceMp3`, `sceMpeg`/`scePsmf`.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::audio::{AudioEngine, CODEC_ATRAC3, CODEC_ATRAC3PLUS, parse_psmf_header};
use crate::cpu::CpuCore;
use crate::disc::{DiscImage, IsoEntry};
use crate::elf_loader;
use crate::ge::{GeCallbacks, GeEngine};
use crate::memory::{MemoryBus, PixelFormat, USER_MEMORY_BASE, VRAM_BASE, VRAM_SIZE};
use crate::prx_loader::{PrxExport, kirk_execute_command};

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
    Mutex { id: u32, count: i32, timeout_us: Option<u64> },
    MsgPipeSend {
        id: u32,
        src_addr: u32,
        size: usize,
        wait_mode: u32,
        result_addr: u32,
        timeout_us: Option<u64>,
    },
    MsgPipeRecv {
        id: u32,
        dst_addr: u32,
        size: usize,
        wait_mode: u32,
        result_addr: u32,
        timeout_us: Option<u64>,
    },
    Vpl { id: u32, size: u32, out_addr_ptr: u32, timeout_us: Option<u64> },
    Fpl { id: u32, out_addr_ptr: u32, timeout_us: Option<u64> },
    Audio { timeout_us: Option<u64> },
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
    name: String,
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

#[derive(Debug, Clone)]
struct HleMutex {
    lock_count: i32,
    owner_thid: Option<u32>,
    _attr: u32,
}

#[derive(Debug, Clone)]
struct HleMsgPipe {
    buffer: VecDeque<u8>,
    max_size: usize,
}

#[derive(Debug, Clone)]
struct HleVpl {
    free_ranges: Vec<(u32, u32)>,
    blocks: HashMap<u32, u32>,
}

impl HleVpl {
    fn new(start: u32, size: u32) -> Self {
        Self {
            free_ranges: vec![(start, start.saturating_add(size))],
            blocks: HashMap::new(),
        }
    }

    fn alloc(&mut self, size: u32) -> Option<u32> {
        let aligned = (size.max(8) + 7) & !7;
        for idx in 0..self.free_ranges.len() {
            let (s, e) = self.free_ranges[idx];
            if e.saturating_sub(s) >= aligned {
                self.free_ranges[idx].0 = s + aligned;
                if self.free_ranges[idx].0 == self.free_ranges[idx].1 {
                    self.free_ranges.remove(idx);
                }
                self.blocks.insert(s, aligned);
                return Some(s);
            }
        }
        None
    }

    fn free(&mut self, ptr: u32) -> bool {
        if let Some(sz) = self.blocks.remove(&ptr) {
            self.free_ranges.push((ptr, ptr.saturating_add(sz)));
            coalesce_ranges(&mut self.free_ranges);
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone)]
struct HleFpl {
    free_addrs: VecDeque<u32>,
    all_blocks: HashMap<u32, bool>,
}

#[derive(Debug, Clone)]
struct SubIntrHandler {
    enabled: bool,
    func_addr: u32,
    arg: u32,
    gp: u32,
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
    base_addr: u32,
    end_addr: u32,
    _modinfo_addr: u32,
}

#[derive(Debug, Clone)]
enum VfsPath {
    Disc(String),
    Memstick(String),
}

/// Estado HLE completo para una sesión de ejecución ELF32 / PRX comercial.
pub struct HleState {
    stubs: HashMap<u32, StubEntry>,
    prx_exports: HashMap<(String, u32), u32>,
    loaded_modules: HashMap<u32, LoadedModule>,
    next_syscall_id: u32,
    next_handle: u32,
    heap_cursor: u32,
    heap_end: u32,
    free_heap_ranges: Vec<(u32, u32)>,
    mem_blocks: HashMap<u32, (u32, u32)>,
    threads: HashMap<u32, HleThread>,
    active_thread_id: u32,
    thread_queue: Vec<u32>,
    callbacks: HashMap<u32, HleCallback>,
    cb_trampoline_addr: u32,
    semaphores: HashMap<u32, HleSemaphore>,
    event_flags: HashMap<u32, u32>,
    lw_mutexes: HashMap<u32, i32>,
    mutexes: HashMap<u32, HleMutex>,
    msg_pipes: HashMap<u32, HleMsgPipe>,
    vpls: HashMap<u32, HleVpl>,
    fpls: HashMap<u32, HleFpl>,
    sub_intrs: HashMap<(u32, u32), SubIntrHandler>,
    intr_enabled: bool,
    open_files: HashMap<i32, OpenFile>,
    open_dirs: HashMap<i32, OpenDir>,
    cwd: String,
    disc_image: Option<Arc<Mutex<DiscImage<File>>>>,
    ms0_root: PathBuf,
    umd_activated: bool,
    umd_callback_id: Option<u32>,
    savedata_status: u32,
    msg_dialog_status: u32,
    osk_status: u32,
    ge: GeEngine,
    pub audio: AudioEngine,
    rng_state: u32,
    rtc_tick_offset: i64,
    pub vblank_count: u64,
    pub syscalls_handled: u64,
    pub unknown_nids_hit: u64,
    unknown_nid_counts: HashMap<(String, u32), u64>,
    last_syscalls: VecDeque<String>,
    stuck_wait_frames: u32,
    last_quantum_cycle: u64,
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
                name: "user_main".into(),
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
            free_heap_ranges: Vec::new(),
            mem_blocks: HashMap::new(),
            threads,
            active_thread_id: 1,
            thread_queue: Vec::new(),
            callbacks: HashMap::new(),
            cb_trampoline_addr: 0,
            semaphores: HashMap::new(),
            event_flags: HashMap::new(),
            lw_mutexes: HashMap::new(),
            mutexes: HashMap::new(),
            msg_pipes: HashMap::new(),
            vpls: HashMap::new(),
            fpls: HashMap::new(),
            sub_intrs: HashMap::new(),
            intr_enabled: true,
            open_files: HashMap::new(),
            open_dirs: HashMap::new(),
            cwd: String::new(),
            disc_image: None,
            ms0_root: std::env::temp_dir().join("novaportable_memstick"),
            umd_activated: false,
            umd_callback_id: None,
            savedata_status: 0,
            msg_dialog_status: 0,
            osk_status: 0,
            ge: GeEngine::new(),
            audio: AudioEngine::new(),
            rng_state: 0x1357_2468,
            rtc_tick_offset: 0,
            vblank_count: 0,
            syscalls_handled: 0,
            unknown_nids_hit: 0,
            unknown_nid_counts: HashMap::new(),
            last_syscalls: VecDeque::with_capacity(24),
            stuck_wait_frames: 0,
            last_quantum_cycle: 0,
            start_time: Instant::now(),
        }
    }

    pub fn reset(&mut self, heap_start: u32) {
        let saved_ms0 = self.ms0_root.clone();
        self.audio.stop_output();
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

    fn current_rtc_tick(&self) -> u64 {
        const EPOCH_0001_TO_1970_US: i64 = 62_135_596_800_000_000;
        let unix_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as i64)
            .unwrap_or(0);
        EPOCH_0001_TO_1970_US
            .saturating_add(unix_us)
            .saturating_add(self.rtc_tick_offset)
            .max(0) as u64
    }

    fn log_missing_nid(&mut self, library: &str, nid: u32, caller_ra: u32) {
        self.unknown_nids_hit = self.unknown_nids_hit.saturating_add(1);
        let key = (library.to_string(), nid);
        let count = self.unknown_nid_counts.entry(key).or_insert(0);
        *count += 1;
        if *count == 1 || *count == 10 || (*count % 100 == 0) {
            log::warn!(
                "[HLE NID FALTANTE] lib={} nid=0x{:08X} ra=0x{:08X} hits={}",
                library,
                nid,
                caller_ra,
                *count
            );
        }
    }

    fn record_syscall(&mut self, library: &str, nid: u32, ra: u32) {
        if self.last_syscalls.len() >= 24 {
            self.last_syscalls.pop_front();
        }
        self.last_syscalls
            .push_back(format!("{library}:0x{nid:08X}@0x{ra:08X}"));
    }

    /// Genera un reporte estructurado de bloqueos, hilos esperando y NIDs faltantes.
    pub fn dump_diagnostics_summary(&self) -> String {
        let mut threads_desc = Vec::new();
        for (&tid, th) in &self.threads {
            if th.finished {
                continue;
            }
            let wdesc = match &th.wait {
                Some(w) => format!("{w:?}"),
                None => "Runnable".to_string(),
            };
            threads_desc.push(format!(
                "thid={tid}({}) pc=0x{:08X} ra=0x{:08X} wait={}",
                th.name, th.pc, th.regs[31], wdesc
            ));
        }
        let mut top_nids: Vec<_> = self.unknown_nid_counts.iter().collect();
        top_nids.sort_by(|a, b| b.1.cmp(a.1));
        let nids_str: Vec<String> = top_nids
            .into_iter()
            .take(8)
            .map(|((lib, nid), c)| format!("{lib}:0x{nid:08X}({c})"))
            .collect();
        let ring: Vec<String> = self.last_syscalls.iter().cloned().collect();
        format!(
            "HLE_DIAG active={} syscalls={} unknown_hits={} | threads=[{}] | top_missing_nids=[{}] | recent_syscalls=[{}]",
            self.active_thread_id,
            self.syscalls_handled,
            self.unknown_nids_hit,
            threads_desc.join("; "),
            nids_str.join(", "),
            ring.join(" -> ")
        )
    }

    /// Preempción cooperativa por quantum de ciclos (~100k ciclos) para evitar que bucles busy-wait
    /// acaparen el planificador e impidan correr a hilos de audio/carga.
    pub fn maybe_preempt_quantum(&mut self, cpu: &mut CpuCore) {
        if cpu.cycles.saturating_sub(self.last_quantum_cycle) < 100_000 {
            return;
        }
        self.last_quantum_cycle = cpu.cycles;
        let has_other_ready = self.thread_queue.iter().any(|tid| {
            self.threads
                .get(tid)
                .map(|t| t.started && !t.finished && t.wait.is_none())
                .unwrap_or(false)
        });
        if has_other_ready {
            let _ = self.switch_to_runnable_thread(cpu);
        }
    }

    /// Avanza temporizadores de hilos bloqueados, drena audio y despacha sub-interrupciones/callbacks VBlank.
    pub fn on_frame_tick(&mut self, cpu: &mut CpuCore) {
        self.vblank_count = self.vblank_count.saturating_add(1);
        let now = self.now_us(cpu);
        self.audio.on_frame_tick();
        self.wake_timed_threads(now, &mut cpu.memory);
        self.wake_waiting_audio();
        self.flush_ge_callbacks(cpu);

        if self.intr_enabled {
            self.dispatch_vblank_sub_intrs(cpu);
        }

        let active_blocked = self
            .threads
            .get(&self.active_thread_id)
            .map(|t| t.wait.is_some() || t.finished)
            .unwrap_or(false);
        if active_blocked {
            let switched = self.switch_to_runnable_thread(cpu);
            if !switched {
                self.stuck_wait_frames = self.stuck_wait_frames.saturating_add(1);
                if self.stuck_wait_frames == 60 || self.stuck_wait_frames % 180 == 0 {
                    log::warn!(
                        "Posible bloqueo ({} frames sin hilo ejecutable): {}",
                        self.stuck_wait_frames,
                        self.dump_diagnostics_summary()
                    );
                }
            } else {
                self.stuck_wait_frames = 0;
            }
        } else {
            self.stuck_wait_frames = 0;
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
        self.record_syscall(&entry.library, entry.nid, cpu.regs[31]);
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
                // sceDisplayGetCurrentHcount (0x773DD3A3) | sceDisplayGetAccumulatedHcount (0x210EAB3A)
                0x773DD3A3 | 0x210EAB3A => {
                    let hcount = if entry.nid == 0x210EAB3A {
                        ((cpu.cycles / 200) & 0xFFFF_FFFF) as u32
                    } else {
                        ((cpu.cycles / 200) % 286) as u32
                    };
                    cpu.set_reg(2, hcount);
                    SyscallAction::Continue
                }
                // sceDisplayIsVblank
                0x4D4E10EC => {
                    let in_vb = if (cpu.cycles / 200) % 286 >= 272 { 1 } else { 0 };
                    cpu.set_reg(2, in_vb);
                    SyscallAction::Continue
                }
                0xDBA6C4C4 => {
                    cpu.fpu[0] = 59.94;
                    cpu.set_reg(2, 59.94f32.to_bits());
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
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
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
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
                            name,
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
                // sceKernelGetSystemTime(sysclockPtr)
                0xDB738F35 => {
                    let us = self.now_us(cpu);
                    if a0 != 0 {
                        cpu.memory.write_u32(a0, us as u32);
                        cpu.memory.write_u32(a0.wrapping_add(4), (us >> 32) as u32);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x82BC5777 => {
                    let us = self.now_us(cpu);
                    cpu.set_reg(2, us as u32);
                    cpu.set_reg(3, (us >> 32) as u32);
                    SyscallAction::Continue
                }
                // sceKernelUSec2SysClock(usec, sysclockPtr)
                0x110DEC9A => {
                    if a1 != 0 {
                        cpu.memory.write_u32(a1, a0);
                        cpu.memory.write_u32(a1.wrapping_add(4), 0);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceKernelSysClock2USec(sysclockPtr, secPtr, usecPtr)
                0xBA6B92E2 => {
                    if a0 != 0 {
                        let lo = cpu.memory.read_u32(a0) as u64;
                        let hi = cpu.memory.read_u32(a0.wrapping_add(4)) as u64;
                        let total = lo | (hi << 32);
                        if a1 != 0 {
                            cpu.memory.write_u32(a1, (total / 1_000_000) as u32);
                        }
                        if a2 != 0 {
                            cpu.memory.write_u32(a2, (total % 1_000_000) as u32);
                        }
                    }
                    cpu.set_reg(2, 0);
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
                // Mutex: Create / Delete / Lock / TryLock / Unlock
                0xB7D098C6 => {
                    let mid = self.alloc_handle();
                    self.mutexes.insert(
                        mid,
                        HleMutex {
                            lock_count: a2 as i32,
                            owner_thid: if a2 > 0 { Some(self.active_thread_id) } else { None },
                            _attr: a1,
                        },
                    );
                    cpu.set_reg(2, mid);
                    SyscallAction::Continue
                }
                0xF8170FBE => {
                    self.mutexes.remove(&a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xB011B11F => {
                    let req = (a1 as i32).max(1);
                    let act_tid = self.active_thread_id;
                    let acquired = if let Some(m) = self.mutexes.get_mut(&a0) {
                        if m.lock_count == 0 || m.owner_thid == Some(act_tid) {
                            m.lock_count += req;
                            m.owner_thid = Some(act_tid);
                            true
                        } else {
                            false
                        }
                    } else {
                        cpu.set_reg(2, 0x8002_01C3u32);
                        return SyscallAction::Continue;
                    };
                    if acquired {
                        cpu.set_reg(2, 0);
                        return SyscallAction::Continue;
                    }
                    let timeout_us = (a2 != 0).then(|| self.now_us(cpu) + cpu.memory.read_u32(a2) as u64);
                    if let Some(th) = self.threads.get_mut(&act_tid) {
                        th.wait = Some(ThreadWait::Mutex {
                            id: a0,
                            count: req,
                            timeout_us,
                        });
                    }
                    if self.switch_to_runnable_thread(cpu) {
                        SyscallAction::Continue
                    } else {
                        SyscallAction::YieldFrame
                    }
                }
                0x0DDCD2C9 => {
                    let req = (a1 as i32).max(1);
                    let act_tid = self.active_thread_id;
                    if let Some(m) = self.mutexes.get_mut(&a0) {
                        if m.lock_count == 0 || m.owner_thid == Some(act_tid) {
                            m.lock_count += req;
                            m.owner_thid = Some(act_tid);
                            cpu.set_reg(2, 0);
                        } else {
                            cpu.set_reg(2, SCE_KERNEL_ERROR_WAIT_TIMEOUT);
                        }
                    } else {
                        cpu.set_reg(2, 0x8002_01C3u32);
                    }
                    SyscallAction::Continue
                }
                0x6B30100F => {
                    let req = (a1 as i32).max(1);
                    if let Some(m) = self.mutexes.get_mut(&a0) {
                        m.lock_count = (m.lock_count - req).max(0);
                        if m.lock_count == 0 {
                            m.owner_thid = None;
                        }
                    }
                    self.wake_waiting_mutex(a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // MsgPipe: Create / Delete / Send / TrySend / Receive / TryReceive
                0x7C0DC2A0 => {
                    let pid = self.alloc_handle();
                    let cap = (a3 as usize).clamp(64, 1024 * 1024);
                    self.msg_pipes.insert(
                        pid,
                        HleMsgPipe {
                            buffer: VecDeque::with_capacity(cap.min(64 * 1024)),
                            max_size: cap,
                        },
                    );
                    cpu.set_reg(2, pid);
                    SyscallAction::Continue
                }
                0xF0B7DA1C => {
                    self.msg_pipes.remove(&a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x876DBFAD | 0x884C9F90 => {
                    let is_blocking = entry.nid == 0x876DBFAD;
                    let sz = a2 as usize;
                    let result_addr = cpu.regs[9]; // $t1
                    let free_space = self
                        .msg_pipes
                        .get(&a0)
                        .map(|p| p.max_size.saturating_sub(p.buffer.len()))
                        .unwrap_or(0);
                    if free_space >= sz {
                        let data = cpu.memory.read_bytes(a1, sz);
                        if let Some(pipe) = self.msg_pipes.get_mut(&a0) {
                            pipe.buffer.extend(data);
                        }
                        if result_addr != 0 {
                            cpu.memory.write_u32(result_addr, sz as u32);
                        }
                        self.wake_waiting_msgpipe_recv(a0, &mut cpu.memory);
                        cpu.set_reg(2, 0);
                        SyscallAction::Continue
                    } else if !is_blocking {
                        cpu.set_reg(2, SCE_KERNEL_ERROR_WAIT_TIMEOUT);
                        SyscallAction::Continue
                    } else {
                        let timeout_ptr = cpu.regs[10]; // $t2
                        let timeout_us = (timeout_ptr != 0)
                            .then(|| self.now_us(cpu) + cpu.memory.read_u32(timeout_ptr) as u64);
                        if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                            th.wait = Some(ThreadWait::MsgPipeSend {
                                id: a0,
                                src_addr: a1,
                                size: sz,
                                wait_mode: a3,
                                result_addr,
                                timeout_us,
                            });
                        }
                        if self.switch_to_runnable_thread(cpu) {
                            SyscallAction::Continue
                        } else {
                            SyscallAction::YieldFrame
                        }
                    }
                }
                0x74829B76 | 0xDF52098F => {
                    let is_blocking = entry.nid == 0x74829B76;
                    let sz = a2 as usize;
                    let result_addr = cpu.regs[9]; // $t1
                    let avail = self.msg_pipes.get(&a0).map(|p| p.buffer.len()).unwrap_or(0);
                    let need = if (a3 & 1) != 0 { 1.min(sz) } else { sz };
                    if avail >= need && (sz == 0 || avail > 0) {
                        let take = sz.min(avail);
                        let mut out = Vec::with_capacity(take);
                        if let Some(pipe) = self.msg_pipes.get_mut(&a0) {
                            for _ in 0..take {
                                if let Some(b) = pipe.buffer.pop_front() {
                                    out.push(b);
                                }
                            }
                        }
                        cpu.memory.write_bytes(a1, &out);
                        if result_addr != 0 {
                            cpu.memory.write_u32(result_addr, out.len() as u32);
                        }
                        self.wake_waiting_msgpipe_send(a0, &mut cpu.memory);
                        cpu.set_reg(2, 0);
                        SyscallAction::Continue
                    } else if !is_blocking {
                        cpu.set_reg(2, SCE_KERNEL_ERROR_WAIT_TIMEOUT);
                        SyscallAction::Continue
                    } else {
                        let timeout_ptr = cpu.regs[10];
                        let timeout_us = (timeout_ptr != 0)
                            .then(|| self.now_us(cpu) + cpu.memory.read_u32(timeout_ptr) as u64);
                        if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                            th.wait = Some(ThreadWait::MsgPipeRecv {
                                id: a0,
                                dst_addr: a1,
                                size: sz,
                                wait_mode: a3,
                                result_addr,
                                timeout_us,
                            });
                        }
                        if self.switch_to_runnable_thread(cpu) {
                            SyscallAction::Continue
                        } else {
                            SyscallAction::YieldFrame
                        }
                    }
                }
                // Vpl: Create / Delete / Allocate / TryAllocate / Free
                0x56C039B5 => {
                    let size = a3.clamp(256, 4 * 1024 * 1024);
                    let base = self.alloc_raw(size);
                    if base == 0 {
                        cpu.set_reg(2, 0x8002_00D9u32);
                    } else {
                        let vid = self.alloc_handle();
                        self.vpls.insert(vid, HleVpl::new(base, size));
                        cpu.set_reg(2, vid);
                    }
                    SyscallAction::Continue
                }
                0x89B3D48C => {
                    self.vpls.remove(&a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xBED27435 | 0xAF36D708 => {
                    let is_blocking = entry.nid == 0xBED27435;
                    let alloc_ptr = self.vpls.get_mut(&a0).and_then(|v| v.alloc(a1));
                    if let Some(ptr) = alloc_ptr {
                        if a2 != 0 {
                            cpu.memory.write_u32(a2, ptr);
                        }
                        cpu.set_reg(2, 0);
                        SyscallAction::Continue
                    } else if !is_blocking {
                        cpu.set_reg(2, SCE_KERNEL_ERROR_WAIT_TIMEOUT);
                        SyscallAction::Continue
                    } else {
                        let timeout_us = (a3 != 0).then(|| self.now_us(cpu) + cpu.memory.read_u32(a3) as u64);
                        if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                            th.wait = Some(ThreadWait::Vpl {
                                id: a0,
                                size: a1,
                                out_addr_ptr: a2,
                                timeout_us,
                            });
                        }
                        if self.switch_to_runnable_thread(cpu) {
                            SyscallAction::Continue
                        } else {
                            SyscallAction::YieldFrame
                        }
                    }
                }
                0xB736E9FF => {
                    if let Some(v) = self.vpls.get_mut(&a0) {
                        v.free(a1);
                    }
                    self.wake_waiting_vpl(a0, &mut cpu.memory);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // Fpl: Create / Delete / Allocate / TryAllocate / Free
                0xC07BB470 => {
                    let block_size = a3.clamp(16, 1024 * 1024);
                    let num_blocks = t0.clamp(1, 4096);
                    let total_size = block_size.saturating_mul(num_blocks);
                    let base = self.alloc_raw(total_size);
                    if base == 0 {
                        cpu.set_reg(2, 0x8002_00D9u32);
                    } else {
                        let fid = self.alloc_handle();
                        let mut free_addrs = VecDeque::with_capacity(num_blocks as usize);
                        let mut all_blocks = HashMap::with_capacity(num_blocks as usize);
                        for i in 0..num_blocks {
                            let addr = base.wrapping_add(i * block_size);
                            free_addrs.push_back(addr);
                            all_blocks.insert(addr, true);
                        }
                        self.fpls.insert(
                            fid,
                            HleFpl {
                                free_addrs,
                                all_blocks,
                            },
                        );
                        cpu.set_reg(2, fid);
                    }
                    SyscallAction::Continue
                }
                0xED1410E0 => {
                    self.fpls.remove(&a0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xD979E9BF | 0x623AE665 => {
                    let is_blocking = entry.nid == 0xD979E9BF;
                    let popped = self.fpls.get_mut(&a0).and_then(|f| {
                        let addr = f.free_addrs.pop_front()?;
                        f.all_blocks.insert(addr, false);
                        Some(addr)
                    });
                    if let Some(addr) = popped {
                        if a1 != 0 {
                            cpu.memory.write_u32(a1, addr);
                        }
                        cpu.set_reg(2, 0);
                        SyscallAction::Continue
                    } else if !is_blocking {
                        cpu.set_reg(2, SCE_KERNEL_ERROR_WAIT_TIMEOUT);
                        SyscallAction::Continue
                    } else {
                        let timeout_us = (a2 != 0).then(|| self.now_us(cpu) + cpu.memory.read_u32(a2) as u64);
                        if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                            th.wait = Some(ThreadWait::Fpl {
                                id: a0,
                                out_addr_ptr: a1,
                                timeout_us,
                            });
                        }
                        if self.switch_to_runnable_thread(cpu) {
                            SyscallAction::Continue
                        } else {
                            SyscallAction::YieldFrame
                        }
                    }
                }
                0xF6414A71 => {
                    if let Some(f) = self.fpls.get_mut(&a0)
                        && let Some(is_free) = f.all_blocks.get_mut(&a1)
                        && !*is_free
                    {
                        *is_free = true;
                        f.free_addrs.push_back(a1);
                    }
                    self.wake_waiting_fpl(a0, &mut cpu.memory);
                    cpu.set_reg(2, 0);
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
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "SysMemUserForUser" => match entry.nid {
                // sceKernelAllocPartitionMemory(partId, name, type, size, addr)
                0x237DBD4F => {
                    let size = a3.max(16);
                    let ptr = if t0 != 0 && a2 == 2 { t0 } else { self.alloc_raw(size) };
                    if ptr == 0 {
                        cpu.set_reg(2, 0x8002_00D9u32);
                    } else {
                        let uid = self.alloc_handle();
                        self.mem_blocks.insert(uid, (ptr, size));
                        cpu.set_reg(2, uid);
                    }
                    SyscallAction::Continue
                }
                // sceKernelGetBlockHeadAddr
                0x9D9A5BA1 => {
                    let addr = self.mem_blocks.get(&a0).map(|(p, _)| *p).unwrap_or(0);
                    cpu.set_reg(2, addr);
                    SyscallAction::Continue
                }
                // sceKernelFreePartitionMemory
                0xB6D61D02 => {
                    if let Some((ptr, size)) = self.mem_blocks.remove(&a0) {
                        self.free_raw(ptr, size);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceKernelMaxFreeMemSize | sceKernelTotalFreeMemSize
                0xA291F107 | 0xF919F628 => {
                    let free_ranges_sum: u32 = self
                        .free_heap_ranges
                        .iter()
                        .map(|(s, e)| e.saturating_sub(*s))
                        .sum();
                    let bump_free = self.heap_end.saturating_sub(self.heap_cursor);
                    let total = if entry.nid == 0xF919F628 {
                        bump_free.saturating_add(free_ranges_sum)
                    } else {
                        let max_block = self
                            .free_heap_ranges
                            .iter()
                            .map(|(s, e)| e.saturating_sub(*s))
                            .max()
                            .unwrap_or(0);
                        bump_free.max(max_block)
                    };
                    cpu.set_reg(2, total);
                    SyscallAction::Continue
                }
                // sceKernelDevkitVersion
                0x3FC9AE6A => {
                    cpu.set_reg(2, 0x0606_0010);
                    SyscallAction::Continue
                }
                // sceKernelPrintf
                0x13A5ABEF => {
                    let msg = cpu.memory.read_cstr(a0, 256);
                    log::info!("[sceKernelPrintf] {}", msg.trim_end());
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "ModuleMgrForUser" => match entry.nid {
                // sceKernelLoadModule | LoadModuleMs | LoadModuleBuffer
                0x977DE386 | 0x710F61B5 | 0xBA889C07 => {
                    let mod_bytes_opt = if entry.nid == 0xBA889C07 {
                        let len = (a0.max(0x1000)).min(16 * 1024 * 1024) as usize;
                        // sceKernelLoadModuleBuffer(bufsize, buf, flags, option) -> PSP orden: a0=bufsize o a0=buf según variante SDK;
                        // Soportamos ptr en a1 (o a0 si a1 < MAIN_RAM_BASE).
                        if a1 >= 0x0800_0000 {
                            Some(cpu.memory.read_bytes(a1, len))
                        } else if a0 >= 0x0800_0000 {
                            Some(cpu.memory.read_bytes(a0, 512 * 1024))
                        } else {
                            None
                        }
                    } else {
                        let path = cpu.memory.read_cstr(a0, 260);
                        match parse_vfs_path(&self.cwd, &path) {
                            VfsPath::Disc(rel) => self.disc_image.as_ref().and_then(|d| {
                                d.lock().ok().and_then(|mut img| {
                                    img.locate_entry(&rel).ok().and_then(|e| img.read_entry_all(&e).ok())
                                })
                            }),
                            VfsPath::Memstick(rel) => self.resolve_ms0_fs_path(&rel).and_then(|p| fs::read(p).ok()),
                        }
                    };

                    if let Some(mod_bytes) = mod_bytes_opt {
                        match self.load_dynamic_prx_bytes(&mod_bytes, cpu) {
                            Ok(mod_id) => {
                                cpu.set_reg(2, mod_id);
                                return SyscallAction::Continue;
                            }
                            Err(err) => {
                                log::warn!("ModuleMgrForUser fallo cargando PRX: {err}");
                            }
                        }
                    }
                    cpu.set_reg(2, 0x8002_0139u32);
                    SyscallAction::Continue
                }
                // sceKernelLoadModuleByID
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
                    if let Some(mod_bytes) = mod_bytes_opt
                        && let Ok(mod_id) = self.load_dynamic_prx_bytes(&mod_bytes, cpu)
                    {
                        cpu.set_reg(2, mod_id);
                        return SyscallAction::Continue;
                    }
                    cpu.set_reg(2, 0x8002_0139u32);
                    SyscallAction::Continue
                }
                // sceKernelStartModule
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
                                    name: format!("mod_{}", m.name),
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
                // sceKernelStopModule | UnloadModule | SelfStopUnloadModule | StopUnloadSelfModuleWithStatus
                0xD1FF982A | 0x2E0911AA | 0xD675EBB8 | 0x644395E2 => {
                    if entry.nid == 0x2E0911AA
                        && let Some(m) = self.loaded_modules.remove(&a0)
                    {
                        self.free_raw(m.base_addr, m.end_addr.saturating_sub(m.base_addr));
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceKernelFindModuleByName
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
                // sceKernelFindModuleByAddress
                0xFB8AE27D => {
                    let found = self
                        .loaded_modules
                        .iter()
                        .find(|(_, m)| a0 >= m.base_addr && a0 < m.end_addr)
                        .map(|(id, _)| *id)
                        .unwrap_or(0x8002_013Bu32);
                    cpu.set_reg(2, found);
                    SyscallAction::Continue
                }
                // sceKernelQueryModuleInfo(modId, infoPtr)
                0x748CBED9 => {
                    if a1 != 0
                        && let Some(m) = self.loaded_modules.get(&a0)
                    {
                        let struct_size = cpu.memory.read_u32(a1).max(96).min(256);
                        cpu.memory.zero_bytes(a1, struct_size as usize);
                        cpu.memory.write_u32(a1, struct_size);
                        cpu.memory.write_u8(a1.wrapping_add(4), 1); // nsegment
                        cpu.memory.write_u32(a1.wrapping_add(8), m.base_addr);
                        cpu.memory
                            .write_u32(a1.wrapping_add(24), m.end_addr.saturating_sub(m.base_addr));
                        cpu.memory.write_u32(a1.wrapping_add(40), m.entry_pc);
                        cpu.memory.write_u32(a1.wrapping_add(44), m.gp);
                        let nb = m.name.as_bytes();
                        let nlen = nb.len().min(27);
                        cpu.memory.write_bytes(a1.wrapping_add(56), &nb[..nlen]);
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8002_013Bu32);
                    }
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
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
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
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
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "sceUtility" => match entry.nid {
                // sceUtilityLoadModule / UnloadModule / LoadAvModule / UnloadAvModule
                0x2A2B3DE0 | 0xE49BFE92 | 0xC629AF26 | 0xF7D8D092 => {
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
                // sceUtilityOskInitStart / Update / ShutdownStart / GetStatus
                0xF6269B82 => {
                    if a0 != 0 {
                        let data_ptr = cpu.memory.read_u32(a0.wrapping_add(0x34));
                        if data_ptr != 0 {
                            let out_text = cpu.memory.read_u32(data_ptr.wrapping_add(0x28));
                            if out_text != 0 {
                                // Escribir "Player\0" en UTF-16LE como resultado por defecto sin bloquear el juego
                                let default_u16 = [b'P' as u16, b'l' as u16, b'a' as u16, b'y' as u16, b'e' as u16, b'r' as u16, 0u16];
                                for (i, &ch) in default_u16.iter().enumerate() {
                                    cpu.memory.write_u16(out_text.wrapping_add((i * 2) as u32), ch);
                                }
                            }
                            cpu.memory.write_u32(data_ptr.wrapping_add(0x04), 2); // PSP_UTILITY_OSK_RESULT_CHANGED
                        }
                    }
                    self.osk_status = 2;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x4B85C861 => {
                    if self.osk_status == 2 {
                        self.osk_status = 3;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x3DFAEBA9 => {
                    self.osk_status = 0;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xF3F76017 => {
                    cpu.set_reg(2, self.osk_status);
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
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
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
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
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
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
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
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
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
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
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "sceRtc" => match entry.nid {
                // sceRtcGetTickResolution
                0xC41C2853 => {
                    cpu.set_reg(2, 1_000_000);
                    SyscallAction::Continue
                }
                // sceRtcGetCurrentTick(tickPtr)
                0x3F7AD767 => {
                    let tick = self.current_rtc_tick();
                    if a0 != 0 {
                        cpu.memory.write_u32(a0, tick as u32);
                        cpu.memory.write_u32(a0.wrapping_add(4), (tick >> 32) as u32);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceRtcSetTick(datePtr, tickPtr)
                0x7ED29E40 => {
                    if a0 != 0 && a1 != 0 {
                        let lo = cpu.memory.read_u32(a1) as u64;
                        let hi = cpu.memory.read_u32(a1.wrapping_add(4)) as u64;
                        write_psp_datetime(&mut cpu.memory, a0, lo | (hi << 32));
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceRtcGetTick(datePtr, tickPtr)
                0x6FF40ACC => {
                    if a0 != 0 && a1 != 0 {
                        let tick = read_psp_datetime_as_tick(&cpu.memory, a0);
                        cpu.memory.write_u32(a1, tick as u32);
                        cpu.memory.write_u32(a1.wrapping_add(4), (tick >> 32) as u32);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceRtcGetCurrentClock | sceRtcGetCurrentClockLocalTime
                0x4CFA57B0 | 0xE7C27D1B => {
                    if a0 != 0 {
                        let tick = self.current_rtc_tick();
                        write_psp_datetime(&mut cpu.memory, a0, tick);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceRtcConvertUtcToLocalTime | sceRtcConvertLocalTimeToUtc
                0x34885E0D | 0x779242A2 => {
                    if a0 != 0 && a1 != 0 {
                        let lo = cpu.memory.read_u32(a0);
                        let hi = cpu.memory.read_u32(a0.wrapping_add(4));
                        cpu.memory.write_u32(a1, lo);
                        cpu.memory.write_u32(a1.wrapping_add(4), hi);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceRtcCheckValid
                0x4B1B5E82 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceRtcGetDaysInMonth(year, month)
                0x05EF322C => {
                    let days = days_in_month(a0 as i32, a1);
                    cpu.set_reg(2, days);
                    SyscallAction::Continue
                }
                // sceRtcGetDayOfWeek(year, month, day)
                0x57726BC1 => {
                    let dow = day_of_week(a0 as i32, a1.max(1), a2.max(1));
                    cpu.set_reg(2, dow);
                    SyscallAction::Continue
                }
                // sceRtcTickAddMicroseconds(dstTick, srcTick, deltaUs64)
                0x26D25A5D => {
                    if a0 != 0 && a1 != 0 {
                        let lo = cpu.memory.read_u32(a1) as u64;
                        let hi = cpu.memory.read_u32(a1.wrapping_add(4)) as u64;
                        let delta = ((a2 as u64) | ((a3 as u64) << 32)) as i64;
                        let res = ((lo | (hi << 32)) as i64).saturating_add(delta).max(0) as u64;
                        cpu.memory.write_u32(a0, res as u32);
                        cpu.memory.write_u32(a0.wrapping_add(4), (res >> 32) as u32);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "InterruptManagerForUser" | "InterruptManager" => match entry.nid {
                // sceKernelRegisterSubIntrHandler(intno, no, handler, arg)
                0xCA04A2B9 => {
                    self.sub_intrs.insert(
                        (a0, a1),
                        SubIntrHandler {
                            enabled: false,
                            func_addr: a2,
                            arg: a3,
                            gp: cpu.regs[28],
                        },
                    );
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceKernelReleaseSubIntrHandler(intno, no)
                0xD61E6961 => {
                    self.sub_intrs.remove(&(a0, a1));
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceKernelEnableSubIntr | sceKernelResumeSubIntr
                0xFB8E22EC | 0x7860E0DC => {
                    if let Some(h) = self.sub_intrs.get_mut(&(a0, a1)) {
                        h.enabled = true;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceKernelDisableSubIntr | sceKernelSuspendSubIntr
                0x8A389411 | 0x5CB5A78B => {
                    if let Some(h) = self.sub_intrs.get_mut(&(a0, a1)) {
                        h.enabled = false;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceKernelIsSubInterruptOccurred
                0xFC4374B8 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceKernelCpuSuspendIntr
                0x494D6D2B => {
                    let prev = if self.intr_enabled { 1 } else { 0 };
                    self.intr_enabled = false;
                    cpu.set_reg(2, prev);
                    SyscallAction::Continue
                }
                // sceKernelCpuResumeIntr | sceKernelCpuResumeIntrWithSync
                0xDB14CBE0 | 0x3B84732D => {
                    self.intr_enabled = a0 != 0;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "semaphore" => match entry.nid {
                // sceUtilsBufferCopyWithRange(out, outSize, in, inSize, cmd)
                0x4C537C72 => {
                    let in_size = (a3 as usize).clamp(4, 4 * 1024 * 1024);
                    let out_size = (a1 as usize).clamp(4, 4 * 1024 * 1024);
                    let in_buf = cpu.memory.read_bytes(a2, in_size);
                    let mut out_buf = vec![0u8; out_size];
                    let res = match kirk_execute_command(t0, &in_buf, &mut out_buf) {
                        Ok(written) => {
                            if a0 != 0 && written > 0 {
                                cpu.memory.write_bytes(a0, &out_buf[..written]);
                            }
                            0u32
                        }
                        Err(_) => 0x8000_0001u32,
                    };
                    cpu.set_reg(2, res);
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "sceAudio" => match entry.nid {
                // sceAudioChReserve(channel, samplecount, format)
                0x5EC81C55 | 0x837701CC => {
                    let res = self.audio.ch_reserve(a0 as i32, a1 as usize, a2);
                    cpu.set_reg(2, res as u32);
                    SyscallAction::Continue
                }
                // sceAudioChRelease(channel)
                0x6FC46853 | 0xAC81DE4F => {
                    let res = self.audio.ch_release(a0 as usize);
                    cpu.set_reg(2, res as u32);
                    SyscallAction::Continue
                }
                // sceAudioGetChannelRestLength | sceAudioGetChannelRestLen
                0xB011922F | 0xE9D97901 => {
                    let rest = self
                        .audio
                        .channels
                        .get(a0 as usize)
                        .map(|c| c.rest_samples as u32)
                        .unwrap_or(0);
                    cpu.set_reg(2, rest);
                    SyscallAction::Continue
                }
                // sceAudioChangeChannelVolume(channel, leftvol, rightvol)
                0xB7E1D8E7 => {
                    let res = self.audio.change_volume(a0 as usize, a1 as i32, a2 as i32);
                    cpu.set_reg(2, res as u32);
                    SyscallAction::Continue
                }
                // sceAudioChangeChannelConfig(channel, format)
                0x95FD0C2D => {
                    if let Some(c) = self.audio.channels.get_mut(a0 as usize) {
                        c.format = a1;
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8026_0008);
                    }
                    SyscallAction::Continue
                }
                // sceAudioSetChannelDataLen(channel, samplecount)
                0xCB2E439E => {
                    if let Some(c) = self.audio.channels.get_mut(a0 as usize) {
                        c.sample_count = ((a1 as usize).clamp(64, 65_472) + 63) & !63;
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8026_0008);
                    }
                    SyscallAction::Continue
                }
                // sceAudioOutput | OutputBlocking | OutputPanned | OutputPannedBlocking (+ 6.60 shifted NIDs)
                0x8C1009B2 | 0x136CAF51 | 0xE2D56B2D | 0x13F592BC | 0xFAD7B114 => {
                    let is_panned = matches!(entry.nid, 0xE2D56B2D | 0x13F592BC);
                    let is_blocking = matches!(entry.nid, 0x136CAF51 | 0x13F592BC | 0xFAD7B114);
                    let (lv, rv, buf_ptr) = if is_panned {
                        (a1 as i32, a2 as i32, a3)
                    } else {
                        (a1 as i32, a1 as i32, a2)
                    };
                    let bytes_need = self
                        .audio
                        .channels
                        .get(a0 as usize)
                        .map(|c| c.sample_count * if c.format == 0x10 { 2 } else { 4 })
                        .unwrap_or(4096)
                        .clamp(256, 262_144);
                    let raw = if buf_ptr != 0 {
                        cpu.memory.read_bytes(buf_ptr, bytes_need)
                    } else {
                        vec![0u8; bytes_need]
                    };
                    let res = self.audio.output_panned(a0 as usize, lv, rv, &raw);
                    cpu.set_reg(2, res as u32);
                    if is_blocking && self.audio.is_output_congested() {
                        let wake = Some(self.now_us(cpu) + 25_000);
                        if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                            th.wait = Some(ThreadWait::Audio { timeout_us: wake });
                        }
                        if self.switch_to_runnable_thread(cpu) {
                            return SyscallAction::Continue;
                        }
                        return SyscallAction::YieldFrame;
                    }
                    SyscallAction::Continue
                }
                // sceAudioSRCChReserve(samplecount, freq, channels)
                0x38553111 => {
                    let res = self.audio.src_reserve(a0 as usize, a1, a2);
                    cpu.set_reg(2, res as u32);
                    SyscallAction::Continue
                }
                // sceAudioSRCChRelease
                0x5C37C0AE => {
                    cpu.set_reg(2, self.audio.src_release() as u32);
                    SyscallAction::Continue
                }
                // sceAudioSRCOutputBlocking(vol, buf)
                0xE0727056 => {
                    let bytes_need = (self.audio.src_channel.sample_count * 4).clamp(256, 262_144);
                    let raw = if a1 != 0 {
                        cpu.memory.read_bytes(a1, bytes_need)
                    } else {
                        vec![0u8; bytes_need]
                    };
                    let res = self.audio.src_output(a0 as i32, &raw);
                    cpu.set_reg(2, res as u32);
                    if self.audio.is_output_congested() {
                        let wake = Some(self.now_us(cpu) + 25_000);
                        if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                            th.wait = Some(ThreadWait::Audio { timeout_us: wake });
                        }
                        if self.switch_to_runnable_thread(cpu) {
                            return SyscallAction::Continue;
                        }
                        return SyscallAction::YieldFrame;
                    }
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "sceSasCore" => match entry.nid {
                // __sceSasInit(sasCore, grain, maxVoices, outMode, sampleRate)
                0x42778A9F => {
                    self.audio.sas.init(a1 as usize, a2 as usize, a3, t0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // __sceSasCore(sasCore, outBuf) | __sceSasCoreWithMix(sasCore, outBuf, lvol, rvol)
                0xA3589D81 | 0x50A14DFC => {
                    let (lv, rv) = if entry.nid == 0x50A14DFC {
                        (a2 as i32, a3 as i32)
                    } else {
                        (0x1000, 0x1000)
                    };
                    let mixed = self.audio.sas.mix_stereo_i16(lv, rv);
                    if a1 != 0 {
                        let mut bytes = Vec::with_capacity(mixed.len() * 2);
                        for &s in &mixed {
                            bytes.extend_from_slice(&s.to_le_bytes());
                        }
                        cpu.memory.write_bytes(a1, &bytes);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // __sceSasSetVoice(sasCore, voice, vagAddr, size, loopMode)
                0x99944089 => {
                    let size = (a3 as usize).min(2 * 1024 * 1024);
                    let data = if a2 != 0 && size > 0 {
                        cpu.memory.read_bytes(a2, size)
                    } else {
                        Vec::new()
                    };
                    self.audio.sas.set_voice_vag(a1 as usize, data, t0);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // __sceSasSetVoicePCM(sasCore, voice, pcmAddr, size, loopStart)
                0xE1CD9561 => {
                    let samples_count = (a3 as usize).min(1024 * 1024);
                    let raw = if a2 != 0 && samples_count > 0 {
                        cpu.memory.read_bytes(a2, samples_count * 2)
                    } else {
                        Vec::new()
                    };
                    let pcm: Vec<i16> = raw
                        .chunks_exact(2)
                        .map(|c| i16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    self.audio.sas.set_voice_pcm(a1 as usize, pcm, t0 as i32);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // __sceSasSetKeyOn | __sceSasSetKeyOff
                0x76F01ACA => {
                    self.audio.sas.key_on(a1 as usize);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xA0CF2FA4 => {
                    self.audio.sas.key_off(a1 as usize);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // __sceSasSetPitch(sasCore, voice, pitch)
                0xAD84D37F => {
                    if let Some(v) = self.audio.sas.voices.get_mut(a1 as usize) {
                        v.pitch = a2;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // __sceSasSetVolume(sasCore, voice, l, r, fxL, fxR)
                0x440CA7D8 => {
                    if let Some(v) = self.audio.sas.voices.get_mut(a1 as usize) {
                        v.vol_left = a2 as i32;
                        v.vol_right = a3 as i32;
                        v.fx_left = t0 as i32;
                        v.fx_right = cpu.regs[9] as i32;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // __sceSasSetADSR | SetADSRmode | SetSimpleADSR
                0x019B25EB => {
                    if let Some(v) = self.audio.sas.voices.get_mut(a1 as usize) {
                        if (a2 & 1) != 0 { v.attack_rate = a3 as i32; }
                        if (a2 & 2) != 0 { v.decay_rate = t0 as i32; }
                        if (a2 & 4) != 0 { v.sustain_rate = cpu.regs[9] as i32; }
                        if (a2 & 8) != 0 { v.release_rate = cpu.regs[10] as i32; }
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x9EC3676A | 0xCBCD4F79 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // __sceSasGetEndFlag
                0x68A46B95 => {
                    cpu.set_reg(2, self.audio.sas.get_end_flag());
                    SyscallAction::Continue
                }
                // __sceSasSetOutputmode | RevType | GetGrain | SetGrain
                0xE855BF76 => {
                    self.audio.sas.output_mode = a1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0x33D4AB37 => {
                    self.audio.sas.rev_type = a1;
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xBD11B7C2 => {
                    cpu.set_reg(2, self.audio.sas.grain_samples as u32);
                    SyscallAction::Continue
                }
                0xD1E0A01E => {
                    self.audio.sas.grain_samples = (a1 as usize).clamp(64, 2048);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "sceAtrac3plus_Library" | "sceAtrac3plus" => match entry.nid {
                // sceAtracGetAtracID(codecType)
                0x780F88D1 => {
                    let id = self.audio.atrac_alloc(a0);
                    cpu.set_reg(2, id as u32);
                    SyscallAction::Continue
                }
                // sceAtracSetData(atracID, buf, bufSize)
                0x0E2A73AB => {
                    let len = (a2 as usize).min(16 * 1024 * 1024);
                    let raw = if a1 != 0 && len > 0 {
                        cpu.memory.read_bytes(a1, len)
                    } else {
                        Vec::new()
                    };
                    let res = self.audio.atrac_set_data(a0 as i32, raw, len, len);
                    cpu.set_reg(2, res as u32);
                    SyscallAction::Continue
                }
                // sceAtracSetDataAndGetID(buf, bufSize)
                0x7A20E7AF => {
                    let len = (a1 as usize).min(16 * 1024 * 1024);
                    let raw = if a0 != 0 && len > 0 {
                        cpu.memory.read_bytes(a0, len)
                    } else {
                        Vec::new()
                    };
                    let codec = if raw.get(20..22) == Some(&[0x70, 0x02]) {
                        CODEC_ATRAC3
                    } else {
                        CODEC_ATRAC3PLUS
                    };
                    let id = self.audio.atrac_alloc(codec);
                    if id >= 0 {
                        self.audio.atrac_set_data(id, raw, len, len);
                    }
                    cpu.set_reg(2, id as u32);
                    SyscallAction::Continue
                }
                // sceAtracSetHalfwayBuffer(atracID, buf, readSize, bufSize)
                0x3F6E26B5 => {
                    let read_len = (a2 as usize).min(16 * 1024 * 1024);
                    let total_len = (a3 as usize).max(read_len).min(16 * 1024 * 1024);
                    let raw = if a1 != 0 && read_len > 0 {
                        cpu.memory.read_bytes(a1, read_len)
                    } else {
                        Vec::new()
                    };
                    let res = self.audio.atrac_set_data(a0 as i32, raw, read_len, total_len);
                    cpu.set_reg(2, res as u32);
                    SyscallAction::Continue
                }
                // sceAtracSetHalfwayBufferAndGetID(buf, readSize, bufSize)
                0x0FAE370E => {
                    let read_len = (a1 as usize).min(16 * 1024 * 1024);
                    let total_len = (a2 as usize).max(read_len).min(16 * 1024 * 1024);
                    let raw = if a0 != 0 && read_len > 0 {
                        cpu.memory.read_bytes(a0, read_len)
                    } else {
                        Vec::new()
                    };
                    let id = self.audio.atrac_alloc(CODEC_ATRAC3PLUS);
                    if id >= 0 {
                        self.audio.atrac_set_data(id, raw, read_len, total_len);
                    }
                    cpu.set_reg(2, id as u32);
                    SyscallAction::Continue
                }
                // sceAtracReleaseAtracID(atracID)
                0x61EB33F5 => {
                    if let Some(Some(ctx)) = self.audio.atrac_slots.get(a0 as usize)
                        && ctx.staging_addr != 0
                    {
                        self.free_raw(ctx.staging_addr, 64 * 1024);
                    }
                    cpu.set_reg(2, self.audio.atrac_release(a0 as i32) as u32);
                    SyscallAction::Continue
                }
                // sceAtracDecodeData(atracID, outSamplesAddr, pSamples, pEnd, pRemainFrame)
                0x6A8C3CD5 => {
                    if let Some((pcm, samples, is_end, remain)) = self.audio.atrac_decode_frame(a0 as i32) {
                        if a1 != 0 && !pcm.is_empty() {
                            let mut bytes = Vec::with_capacity(pcm.len() * 2);
                            for &s in &pcm {
                                bytes.extend_from_slice(&s.to_le_bytes());
                            }
                            cpu.memory.write_bytes(a1, &bytes);
                        }
                        if a2 != 0 {
                            cpu.memory.write_u32(a2, samples as u32);
                        }
                        if a3 != 0 {
                            cpu.memory.write_u32(a3, is_end as u32);
                        }
                        if t0 != 0 {
                            cpu.memory.write_u32(t0, remain as u32);
                        }
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8063_0004u32);
                    }
                    SyscallAction::Continue
                }
                // sceAtracGetRemainFrame(atracID, pRemainFrame)
                0x9AE849A7 => {
                    if let Some(Some(ctx)) = self.audio.atrac_slots.get(a0 as usize) {
                        let rem = if ctx.valid_bytes < ctx.total_size {
                            0
                        } else if ctx.read_cursor >= ctx.valid_bytes {
                            -1
                        } else {
                            ((ctx.valid_bytes - ctx.read_cursor) / ctx.block_align.max(64)) as i32
                        };
                        if a1 != 0 {
                            cpu.memory.write_u32(a1, rem as u32);
                        }
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8063_0004u32);
                    }
                    SyscallAction::Continue
                }
                // sceAtracGetStreamDataInfo(atracID, ppWriteAddr, pWritableBytes, pReadOffset)
                0x5D268707 => {
                    let info = self.audio.atrac_slots.get(a0 as usize).and_then(|s| s.as_ref()).map(|ctx| {
                        let writable = ctx.total_size.saturating_sub(ctx.valid_bytes).min(64 * 1024);
                        (writable, ctx.valid_bytes, ctx.staging_addr)
                    });
                    if let Some((writable, read_offset, existing_staging)) = info {
                        let staging = if existing_staging != 0 {
                            existing_staging
                        } else if writable > 0 {
                            let s = self.alloc_raw(64 * 1024);
                            if let Some(Some(ctx)) = self.audio.atrac_slots.get_mut(a0 as usize) {
                                ctx.staging_addr = s;
                            }
                            s
                        } else {
                            0
                        };
                        if a1 != 0 {
                            cpu.memory.write_u32(a1, staging);
                        }
                        if a2 != 0 {
                            cpu.memory.write_u32(a2, writable as u32);
                        }
                        if a3 != 0 {
                            cpu.memory.write_u32(a3, read_offset as u32);
                        }
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8063_0004u32);
                    }
                    SyscallAction::Continue
                }
                // sceAtracAddStreamData(atracID, bytesToAdd)
                0x7DB31251 => {
                    let n = (a1 as usize).min(256 * 1024);
                    let staging = self
                        .audio
                        .atrac_slots
                        .get(a0 as usize)
                        .and_then(|s| s.as_ref())
                        .map(|c| c.staging_addr)
                        .unwrap_or(0);
                    if staging != 0 && n > 0 {
                        let chunk = cpu.memory.read_bytes(staging, n);
                        let res = self.audio.atrac_add_stream_data(a0 as i32, &chunk);
                        cpu.set_reg(2, res as u32);
                    } else if let Some(Some(ctx)) = self.audio.atrac_slots.get_mut(a0 as usize) {
                        ctx.valid_bytes = (ctx.valid_bytes + n).min(ctx.buffer.len());
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8063_0004u32);
                    }
                    SyscallAction::Continue
                }
                // sceAtracGetNextSample(atracID, pNextSample)
                0x36FAABFB => {
                    if let Some(Some(ctx)) = self.audio.atrac_slots.get(a0 as usize) {
                        if a1 != 0 {
                            cpu.memory.write_u32(a1, ctx.current_sample);
                        }
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8063_0004u32);
                    }
                    SyscallAction::Continue
                }
                // sceAtracGetChannel(atracID, pChannel)
                0x31668BAA => {
                    if let Some(Some(ctx)) = self.audio.atrac_slots.get(a0 as usize) {
                        if a1 != 0 {
                            cpu.memory.write_u32(a1, ctx.channels as u32);
                        }
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8063_0004u32);
                    }
                    SyscallAction::Continue
                }
                // sceAtracSetLoopNum(atracID, loopNum)
                0x868120B5 => {
                    if let Some(Some(ctx)) = self.audio.atrac_slots.get_mut(a0 as usize) {
                        ctx.loop_num = a1 as i32;
                        ctx.loops_remaining = a1 as i32;
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8063_0004u32);
                    }
                    SyscallAction::Continue
                }
                // sceAtracResetPlayPosition(atracID, sample, writeBytesFirst, writeBytesSecond)
                0x644E5607 => {
                    if let Some(Some(ctx)) = self.audio.atrac_slots.get_mut(a0 as usize) {
                        ctx.read_cursor = ctx.data_offset;
                        ctx.current_sample = a1;
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8063_0004u32);
                    }
                    SyscallAction::Continue
                }
                // sceAtracGetMaxSample(atracID, pMaxSample)
                0xD6A5F2F7 => {
                    if let Some(Some(ctx)) = self.audio.atrac_slots.get(a0 as usize) {
                        if a1 != 0 {
                            cpu.memory.write_u32(a1, ctx.max_samples as u32);
                        }
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8063_0004u32);
                    }
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "sceMp3" => match entry.nid {
                // sceMp3InitResource | TermResource
                0x35750070 | 0x3C2FA058 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceMp3ReserveMp3Handle(SceMp3InitArg*)
                0x07EC321A => {
                    let (in_addr, in_size, out_addr, out_size) = if a0 != 0 {
                        (
                            cpu.memory.read_u32(a0.wrapping_add(16)),
                            cpu.memory.read_u32(a0.wrapping_add(20)) as usize,
                            cpu.memory.read_u32(a0.wrapping_add(24)),
                            cpu.memory.read_u32(a0.wrapping_add(28)) as usize,
                        )
                    } else {
                        (0, 16 * 1024, 0, 4608)
                    };
                    let handle = self.audio.mp3_reserve(in_addr, in_size, out_addr, out_size);
                    cpu.set_reg(2, handle as u32);
                    SyscallAction::Continue
                }
                // sceMp3ReleaseMp3Handle
                0xF5478233 => {
                    cpu.set_reg(2, self.audio.mp3_release(a0) as u32);
                    SyscallAction::Continue
                }
                // sceMp3Init
                0x44E07129 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceMp3GetInfoToAddStreamData(handle, ppWrite, pToWrite, pSrcPos)
                0xA703FE0F => {
                    if let Some(st) = self.audio.mp3_handles.get(&a0) {
                        if a1 != 0 {
                            cpu.memory.write_u32(a1, st.in_buf_addr);
                        }
                        if a2 != 0 {
                            cpu.memory.write_u32(a2, st.remaining_capacity() as u32);
                        }
                        if a3 != 0 {
                            cpu.memory.write_u32(a3, st.buffered_len() as u32);
                        }
                        cpu.set_reg(2, 0);
                    } else {
                        cpu.set_reg(2, 0x8067_1101u32);
                    }
                    SyscallAction::Continue
                }
                // sceMp3NotifyAddStreamData(handle, size)
                0x0DB149F4 => {
                    let bytes = self
                        .audio
                        .mp3_handles
                        .get(&a0)
                        .filter(|st| st.in_buf_addr != 0 && a1 > 0)
                        .map(|st| cpu.memory.read_bytes(st.in_buf_addr, (a1 as usize).min(256 * 1024)))
                        .unwrap_or_default();
                    let res = self.audio.mp3_notify_data(a0, &bytes);
                    cpu.set_reg(2, res as u32);
                    SyscallAction::Continue
                }
                // sceMp3CheckStreamDataNeeded
                0xD0A56296 => {
                    let needed = self
                        .audio
                        .mp3_handles
                        .get(&a0)
                        .map(|st| if st.buffered_len() < 4096 { 1 } else { 0 })
                        .unwrap_or(0);
                    cpu.set_reg(2, needed);
                    SyscallAction::Continue
                }
                // sceMp3Decode(handle, ppPcmOut)
                0xD021C0FB => {
                    let pcm = self.audio.mp3_decode(a0);
                    if let Some(st) = self.audio.mp3_handles.get(&a0)
                        && st.out_buf_addr != 0
                        && !pcm.is_empty()
                    {
                        let mut bytes = Vec::with_capacity(pcm.len() * 2);
                        for &s in &pcm {
                            bytes.extend_from_slice(&s.to_le_bytes());
                        }
                        cpu.memory.write_bytes(st.out_buf_addr, &bytes);
                        if a1 != 0 {
                            cpu.memory.write_u32(a1, st.out_buf_addr);
                        }
                        cpu.set_reg(2, bytes.len() as u32);
                    } else {
                        cpu.set_reg(2, 0);
                    }
                    SyscallAction::Continue
                }
                // sceMp3SetLoopNum | GetLoopNum | GetSamplingRate | StartEntry | EndEntry
                0x3CEF484F => {
                    if let Some(st) = self.audio.mp3_handles.get_mut(&a0) {
                        st.loop_num = a1 as i32;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                0xD8F54A51 => {
                    let lp = self.audio.mp3_handles.get(&a0).map(|s| s.loop_num as u32).unwrap_or(0);
                    cpu.set_reg(2, lp);
                    SyscallAction::Continue
                }
                0x8F450998 => {
                    let sr = self.audio.mp3_handles.get(&a0).map(|s| s.sample_rate).unwrap_or(44_100);
                    cpu.set_reg(2, sr);
                    SyscallAction::Continue
                }
                0x8AB81558 | 0x732B042A => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "sceMpeg" | "sceMpegbase" => match entry.nid {
                // sceMpegInit | Finish | RingbufferDestruct | UnRegistStream | FlushAllStream | AvcDecodeMode | FreeAvcEsBuf
                0x682A619B | 0x874624D6 | 0x13407F13 | 0x591A4AA2 | 0x707B7629 | 0xA11C7026
                | 0xCEB870B1 | 0x7AC0321A | 0xBE45C284 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceMpegQueryMemSize
                0xC132E22F => {
                    cpu.set_reg(2, 64 * 1024);
                    SyscallAction::Continue
                }
                // sceMpegRingbufferQueryMemSize(packets)
                0xD7A29F46 => {
                    cpu.set_reg(2, (a0.max(1) * 2048).min(4 * 1024 * 1024));
                    SyscallAction::Continue
                }
                // sceMpegRingbufferConstruct(rbPtr, packets, data, size, callback, cbParam)
                0x37295ED8 => {
                    let rb_id = self.audio.mpeg_create_ringbuffer(a1 as i32, a2);
                    if a0 != 0 {
                        cpu.memory.write_u32(a0, a1);
                        cpu.memory.write_u32(a0.wrapping_add(16), rb_id);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceMpegRingbufferAvailableSize(rbPtr)
                0xB5F6DC87 => {
                    let rb_id = if a0 != 0 { cpu.memory.read_u32(a0.wrapping_add(16)) } else { 0 };
                    let avail = self
                        .audio
                        .mpeg_ringbuffers
                        .get(&rb_id)
                        .map(|rb| rb.packets_total.saturating_sub(rb.packets_queued).max(0) as u32)
                        .unwrap_or(64);
                    cpu.set_reg(2, avail);
                    SyscallAction::Continue
                }
                // sceMpegRingbufferPut(rbPtr, numPackets, available)
                0xB240A59E => {
                    let rb_id = if a0 != 0 { cpu.memory.read_u32(a0.wrapping_add(16)) } else { 0 };
                    let put = (a1 as i32).min(a2 as i32).max(0);
                    if let Some(rb) = self.audio.mpeg_ringbuffers.get_mut(&rb_id) {
                        rb.packets_queued = (rb.packets_queued + put).min(rb.packets_total);
                        if rb.data_addr != 0 && put > 0 {
                            let bytes = cpu.memory.read_bytes(rb.data_addr, ((put as usize) * 2048).min(512 * 1024));
                            rb.raw_stream.extend(bytes);
                        }
                    }
                    cpu.set_reg(2, put as u32);
                    SyscallAction::Continue
                }
                // sceMpegCreate(mpegPtr, data, size, rbPtr, frameWidth, mode, ddrTop)
                0xD8C5F121 => {
                    let rb_id = if a3 != 0 { Some(cpu.memory.read_u32(a3.wrapping_add(16))) } else { None };
                    let sess_id = self.audio.mpeg_create_session(rb_id);
                    if a0 != 0 {
                        cpu.memory.write_u32(a0, sess_id);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceMpegDelete(mpegPtr)
                0x606A4649 => {
                    if a0 != 0 {
                        let sess_id = cpu.memory.read_u32(a0);
                        self.audio.mpeg_sessions.remove(&sess_id);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceMpegRegistStream(mpegPtr, streamType, streamNum)
                0x42560F23 => {
                    let stream_id = self.alloc_handle();
                    cpu.set_reg(2, stream_id);
                    SyscallAction::Continue
                }
                // sceMpegMallocAvcEsBuf
                0xA780CF7E => {
                    let buf = self.alloc_raw(64 * 1024);
                    cpu.set_reg(2, buf);
                    SyscallAction::Continue
                }
                // sceMpegQueryAtracEsSize
                0xF8DCB679 => {
                    if a1 != 0 {
                        cpu.memory.write_u32(a1, 2112);
                    }
                    if a2 != 0 {
                        cpu.memory.write_u32(a2, 8192);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceMpegInitAu
                0x167AFD9E => {
                    if a2 != 0 {
                        cpu.memory.zero_bytes(a2, 64);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // sceMpegGetAvcAu | sceMpegGetAtracAu -> avanza PTS 90 kHz y devuelve EOS limpio cuando se agota
                0xFE246728 | 0xE1CE83A7 => {
                    let sess_id = if a0 != 0 { cpu.memory.read_u32(a0) } else { 0 };
                    let is_video = entry.nid == 0xFE246728;
                    if let Some(sess) = self.audio.mpeg_sessions.get_mut(&sess_id) {
                        if sess.current_pts >= sess.max_pts {
                            cpu.set_reg(2, 0x8061_8001u32); // ERROR_MPEG_NO_DATA -> fin limpio del video
                        } else {
                            let pts = sess.current_pts;
                            if is_video {
                                sess.current_pts = sess.current_pts.saturating_add(3003);
                                sess.video_frames_decoded += 1;
                            } else {
                                sess.audio_frames_decoded += 1;
                            }
                            if a2 != 0 {
                                cpu.memory.write_u32(a2, (pts & 0xFFFF_FFFF) as u32);
                                cpu.memory.write_u32(a2.wrapping_add(4), (pts >> 32) as u32);
                            }
                            cpu.set_reg(2, 0);
                        }
                    } else {
                        cpu.set_reg(2, 0x8061_8001u32);
                    }
                    SyscallAction::Continue
                }
                // sceMpegAvcDecode | sceMpegAtracDecode
                0x0E3C2E9D | 0x800C44DF => {
                    if entry.nid == 0x0E3C2E9D && a3 != 0 {
                        cpu.memory.write_u32(a3, 1); // num_frames = 1
                    } else if entry.nid == 0x800C44DF && a2 != 0 {
                        cpu.memory.zero_bytes(a2, 8192);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            "scePsmf" | "scePsmfPlayer" => match entry.nid {
                // scePsmfVerifyPsmf
                0x2673646B => {
                    let hdr = if a0 != 0 { cpu.memory.read_bytes(a0, 0x80) } else { Vec::new() };
                    let ok = parse_psmf_header(&hdr).is_some();
                    cpu.set_reg(2, if ok { 0 } else { 0x8061_5001 });
                    SyscallAction::Continue
                }
                // scePsmfGetHeaderSize
                0xB78EB9E9 => {
                    if a1 != 0 {
                        cpu.memory.write_u32(a1, 0x800);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // scePsmfSetPsmf
                0xC22C8327 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // scePsmfGetVideoInfo(psmf, videoInfoPtr)
                0x0BA514E5 => {
                    if a1 != 0 {
                        cpu.memory.write_u32(a1, 480);
                        cpu.memory.write_u32(a1.wrapping_add(4), 272);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // scePsmfGetAudioInfo(psmf, audioInfoPtr)
                0xA83F7113 => {
                    if a1 != 0 {
                        cpu.memory.write_u32(a1, 2);
                        cpu.memory.write_u32(a1.wrapping_add(4), 44_100);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // scePsmfPlayerCreate(psmfPtr, dataPtr)
                0x235D8787 => {
                    let pid = self.audio.psmf_player_create();
                    if a0 != 0 {
                        cpu.memory.write_u32(a0, pid);
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // scePsmfPlayerStart(psmfPtr, initInfo, startPts)
                0x95A84EE5 => {
                    let pid = if a0 != 0 { cpu.memory.read_u32(a0) } else { 0 };
                    if let Some(p) = self.audio.psmf_players.get_mut(&pid) {
                        p.status = 4; // PLAYING
                        p.current_pts = a2 as u64;
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // scePsmfPlayerUpdate(psmfPtr)
                0xA0B8CA55 => {
                    let pid = if a0 != 0 { cpu.memory.read_u32(a0) } else { 0 };
                    if let Some(p) = self.audio.psmf_players.get_mut(&pid)
                        && p.status == 4
                    {
                        p.current_pts = p.current_pts.saturating_add(3003);
                        p.frame_count += 1;
                        if p.current_pts >= p.total_pts {
                            p.status = 0x200; // FINISHED
                        }
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // scePsmfPlayerGetVideoData | scePsmfPlayerGetAudioData
                0x46F61F8B | 0xB9848A74 => {
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                // scePsmfPlayerGetCurrentStatus
                0xF8EF08A6 => {
                    let pid = if a0 != 0 { cpu.memory.read_u32(a0) } else { 0 };
                    let st = self.audio.psmf_players.get(&pid).map(|p| p.status).unwrap_or(0x200);
                    cpu.set_reg(2, st);
                    SyscallAction::Continue
                }
                // scePsmfPlayerStop | Delete
                0x1078C008 | 0x9B71A274 => {
                    let pid = if a0 != 0 { cpu.memory.read_u32(a0) } else { 0 };
                    if entry.nid == 0x9B71A274 {
                        self.audio.psmf_players.remove(&pid);
                    } else if let Some(p) = self.audio.psmf_players.get_mut(&pid) {
                        p.status = 2; // STANDBY
                    }
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
                _ => {
                    self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                    cpu.set_reg(2, 0);
                    SyscallAction::Continue
                }
            },

            _ => {
                self.log_missing_nid(&entry.library, entry.nid, cpu.regs[31]);
                cpu.set_reg(2, 0);
                SyscallAction::Continue
            }
        }
    }

    fn load_dynamic_prx_bytes(&mut self, mod_bytes: &[u8], cpu: &mut CpuCore) -> Result<u32, String> {
        let span = elf_loader::inspect_prx_memory_span(mod_bytes).map_err(|e| e.to_string())?;
        let load_base = self.alloc_raw(span);
        if load_base == 0 {
            return Err(format!("Sin RAM libre para PRX de {span} bytes"));
        }
        let info = elf_loader::load_prx_module(mod_bytes, load_base, cpu, self)
            .map_err(|e| e.to_string())?;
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
                base_addr: info.base_addr,
                end_addr: info.end_addr,
                _modinfo_addr: info.modinfo_addr,
            },
        );
        Ok(mod_id)
    }

    fn alloc_handle(&mut self) -> u32 {
        let h = self.next_handle;
        self.next_handle = self.next_handle.saturating_add(1);
        h
    }

    fn alloc_raw(&mut self, size: u32) -> u32 {
        let aligned_size = (size.max(16) + 63) & !63;
        for idx in 0..self.free_heap_ranges.len() {
            let (s, e) = self.free_heap_ranges[idx];
            if e.saturating_sub(s) >= aligned_size {
                self.free_heap_ranges[idx].0 = s + aligned_size;
                if self.free_heap_ranges[idx].0 == self.free_heap_ranges[idx].1 {
                    self.free_heap_ranges.remove(idx);
                }
                return s;
            }
        }
        let ptr = self.heap_cursor;
        if ptr.saturating_add(aligned_size) <= self.heap_end {
            self.heap_cursor = ptr + aligned_size;
            ptr
        } else {
            0
        }
    }

    fn free_raw(&mut self, ptr: u32, size: u32) {
        if ptr == 0 || size == 0 {
            return;
        }
        let aligned_size = (size.max(16) + 63) & !63;
        self.free_heap_ranges
            .push((ptr, ptr.saturating_add(aligned_size)));
        coalesce_ranges(&mut self.free_heap_ranges);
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

    fn dispatch_vblank_sub_intrs(&mut self, cpu: &mut CpuCore) {
        let handlers: Vec<(u32, SubIntrHandler)> = self
            .sub_intrs
            .iter()
            .filter_map(|(&(intr, sub), h)| {
                if intr == 30 && h.enabled && h.func_addr != 0 {
                    Some((sub, h.clone()))
                } else {
                    None
                }
            })
            .collect();

        if handlers.is_empty() {
            return;
        }
        let tramp = self.ensure_cb_trampoline(&mut cpu.memory);
        if tramp == 0 {
            return;
        }
        // Solo apilamos si el hilo activo no está ya dentro de otro handler VBlank
        if let Some(th) = self.threads.get(&self.active_thread_id)
            && th.cb_stack.len() >= 4
        {
            return;
        }
        for (sub_no, h) in handlers {
            if let Some(th) = self.threads.get_mut(&self.active_thread_id) {
                let resume_v0 = cpu.regs[2];
                th.cb_stack.push(SavedCallbackFrame {
                    regs: cpu.regs,
                    pc: cpu.pc,
                    hi: cpu.hi,
                    lo: cpu.lo,
                    resume_v0,
                });
                cpu.regs[4] = sub_no;
                cpu.regs[5] = h.arg;
                cpu.regs[28] = h.gp;
                cpu.regs[31] = tramp;
                cpu.pc = h.func_addr;
                cpu.clear_pending_branch();
            }
        }
    }

    fn wake_waiting_audio(&mut self) {
        if self.audio.is_output_congested() {
            return;
        }
        let waiters: Vec<u32> = self
            .threads
            .iter()
            .filter_map(|(&tid, th)| match th.wait {
                Some(ThreadWait::Audio { .. }) => Some(tid),
                _ => None,
            })
            .collect();
        for tid in waiters {
            if let Some(th) = self.threads.get_mut(&tid) {
                th.wait = None;
                if tid != self.active_thread_id && !self.thread_queue.contains(&tid) {
                    self.thread_queue.push(tid);
                }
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
                Some(ThreadWait::Audio { timeout_us: Some(t) }) if now_us >= *t => {
                    to_wake.push((tid, th.regs[2]));
                }
                Some(ThreadWait::Semaphore { timeout_us: Some(t), .. }) if now_us >= *t => {
                    to_wake.push((tid, SCE_KERNEL_ERROR_WAIT_TIMEOUT));
                }
                Some(ThreadWait::EventFlag { timeout_us: Some(t), .. }) if now_us >= *t => {
                    to_wake.push((tid, SCE_KERNEL_ERROR_WAIT_TIMEOUT));
                }
                Some(ThreadWait::LwMutex { timeout_us: Some(t), .. })
                | Some(ThreadWait::Mutex { timeout_us: Some(t), .. })
                | Some(ThreadWait::MsgPipeSend { timeout_us: Some(t), .. })
                | Some(ThreadWait::MsgPipeRecv { timeout_us: Some(t), .. })
                | Some(ThreadWait::Vpl { timeout_us: Some(t), .. })
                | Some(ThreadWait::Fpl { timeout_us: Some(t), .. })
                | Some(ThreadWait::ThreadEnd { timeout_us: Some(t), .. })
                    if now_us >= *t =>
                {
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

    fn wake_waiting_mutex(&mut self, mutex_id: u32) {
        let waiter = self.threads.iter().find_map(|(&tid, th)| match th.wait {
            Some(ThreadWait::Mutex { id, count, .. }) if id == mutex_id => Some((tid, count)),
            _ => None,
        });
        if let Some((tid, req)) = waiter
            && let Some(m) = self.mutexes.get_mut(&mutex_id)
            && m.lock_count == 0
        {
            m.lock_count = req;
            m.owner_thid = Some(tid);
            if let Some(th) = self.threads.get_mut(&tid) {
                th.wait = None;
                th.regs[2] = 0;
                if tid != self.active_thread_id && !self.thread_queue.contains(&tid) {
                    self.thread_queue.push(tid);
                }
            }
        }
    }

    fn wake_waiting_msgpipe_recv(&mut self, pipe_id: u32, memory: &mut MemoryBus) {
        let waiters: Vec<(u32, u32, usize, u32, u32)> = self
            .threads
            .iter()
            .filter_map(|(&tid, th)| match th.wait {
                Some(ThreadWait::MsgPipeRecv {
                    id,
                    dst_addr,
                    size,
                    wait_mode,
                    result_addr,
                    ..
                }) if id == pipe_id => Some((tid, dst_addr, size, wait_mode, result_addr)),
                _ => None,
            })
            .collect();
        for (tid, dst, sz, mode, res_addr) in waiters {
            let avail = self.msg_pipes.get(&pipe_id).map(|p| p.buffer.len()).unwrap_or(0);
            let need = if (mode & 1) != 0 { 1.min(sz) } else { sz };
            if avail >= need && avail > 0 {
                let take = sz.min(avail);
                let mut out = Vec::with_capacity(take);
                if let Some(pipe) = self.msg_pipes.get_mut(&pipe_id) {
                    for _ in 0..take {
                        if let Some(b) = pipe.buffer.pop_front() {
                            out.push(b);
                        }
                    }
                }
                memory.write_bytes(dst, &out);
                if res_addr != 0 {
                    memory.write_u32(res_addr, out.len() as u32);
                }
                if let Some(th) = self.threads.get_mut(&tid) {
                    th.wait = None;
                    th.regs[2] = 0;
                    if tid != self.active_thread_id && !self.thread_queue.contains(&tid) {
                        self.thread_queue.push(tid);
                    }
                }
            }
        }
    }

    fn wake_waiting_msgpipe_send(&mut self, pipe_id: u32, memory: &mut MemoryBus) {
        let waiters: Vec<(u32, u32, usize, u32)> = self
            .threads
            .iter()
            .filter_map(|(&tid, th)| match th.wait {
                Some(ThreadWait::MsgPipeSend {
                    id,
                    src_addr,
                    size,
                    result_addr,
                    ..
                }) if id == pipe_id => Some((tid, src_addr, size, result_addr)),
                _ => None,
            })
            .collect();
        for (tid, src, sz, res_addr) in waiters {
            let free_sp = self
                .msg_pipes
                .get(&pipe_id)
                .map(|p| p.max_size.saturating_sub(p.buffer.len()))
                .unwrap_or(0);
            if free_sp >= sz {
                let data = memory.read_bytes(src, sz);
                if let Some(pipe) = self.msg_pipes.get_mut(&pipe_id) {
                    pipe.buffer.extend(data);
                }
                if res_addr != 0 {
                    memory.write_u32(res_addr, sz as u32);
                }
                if let Some(th) = self.threads.get_mut(&tid) {
                    th.wait = None;
                    th.regs[2] = 0;
                    if tid != self.active_thread_id && !self.thread_queue.contains(&tid) {
                        self.thread_queue.push(tid);
                    }
                }
            }
        }
    }

    fn wake_waiting_vpl(&mut self, vpl_id: u32, memory: &mut MemoryBus) {
        let waiters: Vec<(u32, u32, u32)> = self
            .threads
            .iter()
            .filter_map(|(&tid, th)| match th.wait {
                Some(ThreadWait::Vpl {
                    id,
                    size,
                    out_addr_ptr,
                    ..
                }) if id == vpl_id => Some((tid, size, out_addr_ptr)),
                _ => None,
            })
            .collect();
        for (tid, sz, out_ptr) in waiters {
            if let Some(ptr) = self.vpls.get_mut(&vpl_id).and_then(|v| v.alloc(sz)) {
                if out_ptr != 0 {
                    memory.write_u32(out_ptr, ptr);
                }
                if let Some(th) = self.threads.get_mut(&tid) {
                    th.wait = None;
                    th.regs[2] = 0;
                    if tid != self.active_thread_id && !self.thread_queue.contains(&tid) {
                        self.thread_queue.push(tid);
                    }
                }
            }
        }
    }

    fn wake_waiting_fpl(&mut self, fpl_id: u32, memory: &mut MemoryBus) {
        let waiters: Vec<(u32, u32)> = self
            .threads
            .iter()
            .filter_map(|(&tid, th)| match th.wait {
                Some(ThreadWait::Fpl {
                    id, out_addr_ptr, ..
                }) if id == fpl_id => Some((tid, out_addr_ptr)),
                _ => None,
            })
            .collect();
        for (tid, out_ptr) in waiters {
            if let Some(ptr) = self.fpls.get_mut(&fpl_id).and_then(|f| {
                let a = f.free_addrs.pop_front()?;
                f.all_blocks.insert(a, false);
                Some(a)
            }) {
                if out_ptr != 0 {
                    memory.write_u32(out_ptr, ptr);
                }
                if let Some(th) = self.threads.get_mut(&tid) {
                    th.wait = None;
                    th.regs[2] = 0;
                    if tid != self.active_thread_id && !self.thread_queue.contains(&tid) {
                        self.thread_queue.push(tid);
                    }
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

fn coalesce_ranges(ranges: &mut Vec<(u32, u32)>) {
    if ranges.len() <= 1 {
        return;
    }
    ranges.sort_unstable_by_key(|&(s, _)| s);
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges.drain(..) {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    *ranges = merged;
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn days_from_civil_0001(year: i32, month: u32, day: u32) -> i64 {
    let mut y = year as i64;
    let m = month.clamp(1, 12) as i64;
    let d = day.clamp(1, 31) as i64;
    if m <= 2 {
        y -= 1;
    }
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 306
}

fn day_of_week(year: i32, month: u32, day: u32) -> u32 {
    // 0001-01-01 fue lunes (1) en el calendario gregoriano proléptico; PSP devuelve 0=Domingo..6=Sábado
    let days = days_from_civil_0001(year, month, day);
    (days + 1).rem_euclid(7) as u32
}

fn write_psp_datetime(memory: &mut MemoryBus, addr: u32, psp_tick_us: u64) {
    let total_secs = (psp_tick_us / 1_000_000) as i64;
    let micro = (psp_tick_us % 1_000_000) as u32;
    let days_since_0001 = total_secs.div_euclid(86_400);
    let sec_of_day = total_secs.rem_euclid(86_400);

    let z = days_since_0001 + 306;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u16;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u16;
    let year = (y + if m <= 2 { 1 } else { 0 }) as u16;

    let hour = (sec_of_day / 3600) as u16;
    let minute = ((sec_of_day % 3600) / 60) as u16;
    let second = (sec_of_day % 60) as u16;

    memory.write_u16(addr, year);
    memory.write_u16(addr.wrapping_add(2), m);
    memory.write_u16(addr.wrapping_add(4), d);
    memory.write_u16(addr.wrapping_add(6), hour);
    memory.write_u16(addr.wrapping_add(8), minute);
    memory.write_u16(addr.wrapping_add(10), second);
    memory.write_u32(addr.wrapping_add(12), micro);
}

fn read_psp_datetime_as_tick(memory: &MemoryBus, addr: u32) -> u64 {
    let year = memory.read_u16(addr) as i32;
    let month = memory.read_u16(addr.wrapping_add(2)) as u32;
    let day = memory.read_u16(addr.wrapping_add(4)) as u32;
    let hour = memory.read_u16(addr.wrapping_add(6)) as i64;
    let minute = memory.read_u16(addr.wrapping_add(8)) as i64;
    let second = memory.read_u16(addr.wrapping_add(10)) as i64;
    let micro = memory.read_u32(addr.wrapping_add(12)) as i64;

    let days = days_from_civil_0001(year.max(1), month, day);
    let total_us = days
        .saturating_mul(86_400)
        .saturating_add(hour * 3600 + minute * 60 + second)
        .saturating_mul(1_000_000)
        .saturating_add(micro);
    total_us.max(0) as u64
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

    #[test]
    fn hle_rtc_datetime_and_calendar_roundtrip() {
        let mut cpu = CpuCore::new();
        let mut hle = HleState::new();

        let res_id = hle.register_stub("sceRtc".into(), 0xC41C2853, USER_MEMORY_BASE);
        let cur_id = hle.register_stub("sceRtc".into(), 0x3F7AD767, USER_MEMORY_BASE + 8);
        let set_tick_id = hle.register_stub("sceRtc".into(), 0x7ED29E40, USER_MEMORY_BASE + 16);
        let get_tick_id = hle.register_stub("sceRtc".into(), 0x6FF40ACC, USER_MEMORY_BASE + 24);
        let dim_id = hle.register_stub("sceRtc".into(), 0x05EF322C, USER_MEMORY_BASE + 32);
        let dow_id = hle.register_stub("sceRtc".into(), 0x57726BC1, USER_MEMORY_BASE + 40);

        hle.dispatch_syscall(res_id, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 1_000_000);

        cpu.regs[4] = 2024;
        cpu.regs[5] = 2;
        hle.dispatch_syscall(dim_id, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 29);

        cpu.regs[4] = 2024;
        cpu.regs[5] = 1;
        cpu.regs[6] = 1;
        hle.dispatch_syscall(dow_id, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 1); // Lunes

        let tick_ptr = USER_MEMORY_BASE + 0x1000;
        let date_ptr = USER_MEMORY_BASE + 0x1020;
        let tick2_ptr = USER_MEMORY_BASE + 0x1040;
        cpu.regs[4] = tick_ptr;
        hle.dispatch_syscall(cur_id, &mut cpu, 0, 128, 128);

        cpu.regs[4] = date_ptr;
        cpu.regs[5] = tick_ptr;
        hle.dispatch_syscall(set_tick_id, &mut cpu, 0, 128, 128);
        assert!(cpu.memory.read_u16(date_ptr) >= 2024);

        cpu.regs[4] = date_ptr;
        cpu.regs[5] = tick2_ptr;
        hle.dispatch_syscall(get_tick_id, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.memory.read_u32(tick_ptr), cpu.memory.read_u32(tick2_ptr));
        assert_eq!(
            cpu.memory.read_u32(tick_ptr + 4),
            cpu.memory.read_u32(tick2_ptr + 4)
        );
    }

    #[test]
    fn hle_vblank_subintr_dispatches_on_frame_tick() {
        let mut cpu = CpuCore::new();
        let mut hle = HleState::new();

        let isr_fn = USER_MEMORY_BASE + 0x500;
        cpu.load_program(
            isr_fn,
            &[
                0x3C08_0001, // lui $t0, 0x0001 (scratchpad)
                0xAD05_0004, // sw $a1, 4($t0) -> guarda el arg recibido
                0x03E0_0008, // jr $ra
                0x0000_0000, // nop
            ],
        );

        let reg_id = hle.register_stub("InterruptManagerForUser".into(), 0xCA04A2B9, USER_MEMORY_BASE);
        let en_id = hle.register_stub("InterruptManagerForUser".into(), 0xFB8E22EC, USER_MEMORY_BASE + 8);

        cpu.pc = USER_MEMORY_BASE + 0x200;
        cpu.regs[4] = 30; // PSP_VBLANK_INT
        cpu.regs[5] = 0;
        cpu.regs[6] = isr_fn;
        cpu.regs[7] = 0xCAFE_BABE;
        hle.dispatch_syscall(reg_id, &mut cpu, 0, 128, 128);

        cpu.regs[4] = 30;
        cpu.regs[5] = 0;
        hle.dispatch_syscall(en_id, &mut cpu, 0, 128, 128);

        hle.on_frame_tick(&mut cpu);
        assert_eq!(cpu.pc, isr_fn);

        for _ in 0..16 {
            if let crate::cpu::CpuStepOutcome::Syscall(c) = cpu.step_with_syscall() {
                hle.dispatch_syscall(c, &mut cpu, 0, 128, 128);
                break;
            }
        }
        assert_eq!(cpu.pc, USER_MEMORY_BASE + 0x200);
        assert_eq!(cpu.memory.read_u32(0x0001_0004), 0xCAFE_BABE);
    }

    #[test]
    fn hle_mutex_msgpipe_vpl_and_fpl_sync_work() {
        let mut cpu = CpuCore::new();
        let mut hle = HleState::new();

        let mtx_create = hle.register_stub("ThreadManForUser".into(), 0xB7D098C6, USER_MEMORY_BASE);
        let mtx_lock = hle.register_stub("ThreadManForUser".into(), 0xB011B11F, USER_MEMORY_BASE + 8);
        let mtx_unlock = hle.register_stub("ThreadManForUser".into(), 0x6B30100F, USER_MEMORY_BASE + 16);
        let pipe_create = hle.register_stub("ThreadManForUser".into(), 0x7C0DC2A0, USER_MEMORY_BASE + 24);
        let pipe_send = hle.register_stub("ThreadManForUser".into(), 0x876DBFAD, USER_MEMORY_BASE + 32);
        let pipe_recv = hle.register_stub("ThreadManForUser".into(), 0x74829B76, USER_MEMORY_BASE + 40);
        let vpl_create = hle.register_stub("ThreadManForUser".into(), 0x56C039B5, USER_MEMORY_BASE + 48);
        let vpl_alloc = hle.register_stub("ThreadManForUser".into(), 0xBED27435, USER_MEMORY_BASE + 56);
        let vpl_free = hle.register_stub("ThreadManForUser".into(), 0xB736E9FF, USER_MEMORY_BASE + 64);

        // Mutex
        cpu.regs[6] = 0; // initCount = 0
        hle.dispatch_syscall(mtx_create, &mut cpu, 0, 128, 128);
        let mid = cpu.regs[2];
        cpu.regs[4] = mid;
        cpu.regs[5] = 1;
        cpu.regs[6] = 0;
        hle.dispatch_syscall(mtx_lock, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 0);
        hle.dispatch_syscall(mtx_unlock, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 0);

        // MsgPipe
        cpu.regs[7] = 128;
        hle.dispatch_syscall(pipe_create, &mut cpu, 0, 128, 128);
        let pid = cpu.regs[2];
        let src = USER_MEMORY_BASE + 0x2000;
        let dst = USER_MEMORY_BASE + 0x2100;
        cpu.memory.write_bytes(src, b"NOVA_PIPE");
        cpu.regs[4] = pid;
        cpu.regs[5] = src;
        cpu.regs[6] = 9;
        cpu.regs[7] = 0;
        cpu.regs[9] = 0;
        hle.dispatch_syscall(pipe_send, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 0);
        cpu.regs[5] = dst;
        hle.dispatch_syscall(pipe_recv, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 0);
        assert_eq!(cpu.memory.read_bytes(dst, 9), b"NOVA_PIPE");

        // VPL
        cpu.regs[7] = 1024;
        hle.dispatch_syscall(vpl_create, &mut cpu, 0, 128, 128);
        let vid = cpu.regs[2];
        let out_ptr = USER_MEMORY_BASE + 0x2200;
        cpu.regs[4] = vid;
        cpu.regs[5] = 256;
        cpu.regs[6] = out_ptr;
        cpu.regs[7] = 0;
        hle.dispatch_syscall(vpl_alloc, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 0);
        let blk = cpu.memory.read_u32(out_ptr);
        assert!(blk >= USER_MEMORY_BASE);
        cpu.regs[4] = vid;
        cpu.regs[5] = blk;
        hle.dispatch_syscall(vpl_free, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 0);
    }

    #[test]
    fn hle_missing_nid_diagnostics_and_audio_syscall_work() {
        let mut cpu = CpuCore::new();
        let mut hle = HleState::new();

        let unk = hle.register_stub("sceNetAdhoc".into(), 0xDEAD_BEEF, USER_MEMORY_BASE);
        let aud_res = hle.register_stub("sceAudio".into(), 0x5EC81C55, USER_MEMORY_BASE + 8);
        let aud_out = hle.register_stub("sceAudio".into(), 0x136CAF51, USER_MEMORY_BASE + 16);

        cpu.regs[31] = USER_MEMORY_BASE + 0x1234;
        hle.dispatch_syscall(unk, &mut cpu, 0, 128, 128);
        assert_eq!(hle.unknown_nids_hit, 1);
        let diag = hle.dump_diagnostics_summary();
        assert!(diag.contains("sceNetAdhoc:0xDEADBEEF(1)"));

        cpu.regs[4] = 0xFFFF_FFFF; // auto channel (-1)
        cpu.regs[5] = 128;
        cpu.regs[6] = 0;
        hle.dispatch_syscall(aud_res, &mut cpu, 0, 128, 128);
        let ch = cpu.regs[2];
        assert_eq!(ch, 0);

        let pcm_ptr = USER_MEMORY_BASE + 0x3000;
        cpu.memory.zero_bytes(pcm_ptr, 512);
        cpu.regs[4] = ch;
        cpu.regs[5] = 0x8000;
        cpu.regs[6] = pcm_ptr;
        hle.dispatch_syscall(aud_out, &mut cpu, 0, 128, 128);
        assert_eq!(cpu.regs[2], 128);
        assert!(hle.audio.mixed_frames_total >= 128);
    }
}
