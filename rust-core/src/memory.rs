//! Bus de memoria real de la arquitectura portátil (Scratchpad, VRAM y RAM Principal).
//! Traduce direcciones virtuales/uncached (`0x0001_0000`, `0x0400_0000`, `0x0800_0000`,
//! espejos `0x4000_0000` / `0x8000_0000`) hacia sus regiones físicas en little-endian.
//! Incluye decodificación de framebuffer VRAM para formatos RGB565, RGBA5551, RGBA4444 y RGBA8888.

pub const SCRATCHPAD_BASE: u32 = 0x0001_0000;
pub const SCRATCHPAD_SIZE: usize = 16 * 1024; // 16 KiB

pub const VRAM_BASE: u32 = 0x0400_0000;
pub const VRAM_SIZE: usize = 2 * 1024 * 1024; // 2 MiB

pub const MAIN_RAM_BASE: u32 = 0x0800_0000;
pub const MAIN_RAM_SIZE: usize = 64 * 1024 * 1024; // 64 MiB (soporta modelos 32 MiB y 64 MiB)
pub const USER_MEMORY_BASE: u32 = 0x0880_0000;

pub const SCREEN_WIDTH: usize = 480;
pub const SCREEN_HEIGHT: usize = 272;
pub const FB_STRIDE_PIXELS: usize = 512;

/// Formatos de píxel soportados por `sceDisplaySetFrameBuf`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PixelFormat {
    Rgb565 = 0,
    Rgba5551 = 1,
    Rgba4444 = 2,
    #[default]
    Rgba8888 = 3,
}

impl PixelFormat {
    pub fn from_u32(val: u32) -> Self {
        match val {
            0 => Self::Rgb565,
            1 => Self::Rgba5551,
            2 => Self::Rgba4444,
            _ => Self::Rgba8888,
        }
    }

    pub fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgba8888 => 4,
            Self::Rgb565 | Self::Rgba5551 | Self::Rgba4444 => 2,
        }
    }
}

/// Regiones físicas mapeadas dentro del bus de memoria.
enum MemoryRegion {
    Scratchpad(usize),
    Vram(usize),
    MainRam(usize),
}

/// Bus de memoria completo para el núcleo MIPS32r2, VFPU y la salida de video OpenGL ES.
#[derive(Debug, Clone)]
pub struct MemoryBus {
    scratchpad: Vec<u8>,
    vram: Vec<u8>,
    main_ram: Vec<u8>,
    pub fb_vram_offset: usize,
    pub fb_in_main_ram: bool,
    pub fb_ram_offset: usize,
    pub fb_stride: usize,
    pub fb_format: PixelFormat,
    pub code_generation: u64,
}

impl Default for MemoryBus {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryBus {
    pub fn new() -> Self {
        Self {
            scratchpad: vec![0; SCRATCHPAD_SIZE],
            vram: vec![0; VRAM_SIZE],
            main_ram: vec![0; MAIN_RAM_SIZE],
            fb_vram_offset: 0,
            fb_in_main_ram: false,
            fb_ram_offset: 0,
            fb_stride: FB_STRIDE_PIXELS,
            fb_format: PixelFormat::Rgba8888,
            code_generation: 1,
        }
    }

    pub fn reset(&mut self) {
        self.scratchpad.fill(0);
        self.vram.fill(0);
        self.main_ram.fill(0);
        self.fb_vram_offset = 0;
        self.fb_in_main_ram = false;
        self.fb_ram_offset = 0;
        self.fb_stride = FB_STRIDE_PIXELS;
        self.fb_format = PixelFormat::Rgba8888;
        self.code_generation = self.code_generation.wrapping_add(1);
    }

    #[inline]
    pub fn invalidate_code_cache(&mut self) {
        self.code_generation = self.code_generation.wrapping_add(1);
    }

    /// Configura el puntero, stride y formato del framebuffer desde `sceDisplaySetFrameBuf`.
    pub fn set_framebuffer(&mut self, top_addr: u32, buffer_width: usize, pixel_format: PixelFormat) {
        let phys = top_addr & 0x1FFF_FFFF;
        self.fb_stride = buffer_width.max(SCREEN_WIDTH).min(2048);
        self.fb_format = pixel_format;

        if phys >= VRAM_BASE && ((phys - VRAM_BASE) as usize) < VRAM_SIZE {
            self.fb_in_main_ram = false;
            self.fb_vram_offset = (phys - VRAM_BASE) as usize;
        } else if phys >= MAIN_RAM_BASE && ((phys - MAIN_RAM_BASE) as usize) < MAIN_RAM_SIZE {
            self.fb_in_main_ram = true;
            self.fb_ram_offset = (phys - MAIN_RAM_BASE) as usize;
        }
    }

    /// Normaliza espejos uncached/kernel (bits altos 0x4... y 0x8...) hacia direcciones físicas.
    #[inline]
    fn resolve(&self, virtual_addr: u32, access_len: usize) -> Option<MemoryRegion> {
        let addr = virtual_addr & 0x1FFF_FFFF;

        if addr >= SCRATCHPAD_BASE && (addr - SCRATCHPAD_BASE) as usize + access_len <= SCRATCHPAD_SIZE {
            return Some(MemoryRegion::Scratchpad((addr - SCRATCHPAD_BASE) as usize));
        }
        if addr >= VRAM_BASE && (addr - VRAM_BASE) as usize + access_len <= VRAM_SIZE {
            return Some(MemoryRegion::Vram((addr - VRAM_BASE) as usize));
        }
        if addr >= MAIN_RAM_BASE && (addr - MAIN_RAM_BASE) as usize + access_len <= MAIN_RAM_SIZE {
            return Some(MemoryRegion::MainRam((addr - MAIN_RAM_BASE) as usize));
        }
        None
    }

    pub fn read_u8(&self, addr: u32) -> u8 {
        match self.resolve(addr, 1) {
            Some(MemoryRegion::Scratchpad(off)) => self.scratchpad[off],
            Some(MemoryRegion::Vram(off)) => self.vram[off],
            Some(MemoryRegion::MainRam(off)) => self.main_ram[off],
            None => 0,
        }
    }

    pub fn read_u16(&self, addr: u32) -> u16 {
        match self.resolve(addr, 2) {
            Some(MemoryRegion::Scratchpad(off)) => {
                u16::from_le_bytes([self.scratchpad[off], self.scratchpad[off + 1]])
            }
            Some(MemoryRegion::Vram(off)) => {
                u16::from_le_bytes([self.vram[off], self.vram[off + 1]])
            }
            Some(MemoryRegion::MainRam(off)) => {
                u16::from_le_bytes([self.main_ram[off], self.main_ram[off + 1]])
            }
            None => 0,
        }
    }

    pub fn read_u32(&self, addr: u32) -> u32 {
        match self.resolve(addr, 4) {
            Some(MemoryRegion::Scratchpad(off)) => {
                u32::from_le_bytes(self.scratchpad[off..off + 4].try_into().unwrap())
            }
            Some(MemoryRegion::Vram(off)) => {
                u32::from_le_bytes(self.vram[off..off + 4].try_into().unwrap())
            }
            Some(MemoryRegion::MainRam(off)) => {
                u32::from_le_bytes(self.main_ram[off..off + 4].try_into().unwrap())
            }
            None => 0,
        }
    }

    pub fn write_u8(&mut self, addr: u32, val: u8) {
        match self.resolve(addr, 1) {
            Some(MemoryRegion::Scratchpad(off)) => self.scratchpad[off] = val,
            Some(MemoryRegion::Vram(off)) => self.vram[off] = val,
            Some(MemoryRegion::MainRam(off)) => self.main_ram[off] = val,
            None => {}
        }
    }

    pub fn write_u16(&mut self, addr: u32, val: u16) {
        let bytes = val.to_le_bytes();
        match self.resolve(addr, 2) {
            Some(MemoryRegion::Scratchpad(off)) => self.scratchpad[off..off + 2].copy_from_slice(&bytes),
            Some(MemoryRegion::Vram(off)) => self.vram[off..off + 2].copy_from_slice(&bytes),
            Some(MemoryRegion::MainRam(off)) => self.main_ram[off..off + 2].copy_from_slice(&bytes),
            None => {}
        }
    }

    pub fn write_u32(&mut self, addr: u32, val: u32) {
        let bytes = val.to_le_bytes();
        match self.resolve(addr, 4) {
            Some(MemoryRegion::Scratchpad(off)) => self.scratchpad[off..off + 4].copy_from_slice(&bytes),
            Some(MemoryRegion::Vram(off)) => self.vram[off..off + 4].copy_from_slice(&bytes),
            Some(MemoryRegion::MainRam(off)) => self.main_ram[off..off + 4].copy_from_slice(&bytes),
            None => {}
        }
    }

    /// Lee una cadena terminada en `\0` desde la memoria del emulador (para syscalls HLE).
    pub fn read_cstr(&self, addr: u32, max_len: usize) -> String {
        let mut bytes = Vec::new();
        for i in 0..max_len {
            let b = self.read_u8(addr.wrapping_add(i as u32));
            if b == 0 {
                break;
            }
            bytes.push(b);
        }
        String::from_utf8_lossy(&bytes).to_string()
    }

    /// Lee un bloque de bytes desde memoria hacia un buffer del host.
    pub fn read_bytes(&self, addr: u32, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            out.push(self.read_u8(addr.wrapping_add(i as u32)));
        }
        out
    }

    /// Copia un bloque completo de bytes (por ejemplo segmentos ELF `.text`/`.data`) en memoria.
    pub fn write_bytes(&mut self, addr: u32, data: &[u8]) -> bool {
        if data.is_empty() {
            return true;
        }
        match self.resolve(addr, data.len()) {
            Some(MemoryRegion::Scratchpad(off)) => {
                self.scratchpad[off..off + data.len()].copy_from_slice(data);
                true
            }
            Some(MemoryRegion::Vram(off)) => {
                self.vram[off..off + data.len()].copy_from_slice(data);
                true
            }
            Some(MemoryRegion::MainRam(off)) => {
                self.main_ram[off..off + data.len()].copy_from_slice(data);
                true
            }
            None => false,
        }
    }

    /// Rellena un rango con ceros (útil para secciones `.bss` de ejecutables ELF).
    pub fn zero_bytes(&mut self, addr: u32, len: usize) -> bool {
        if len == 0 {
            return true;
        }
        match self.resolve(addr, len) {
            Some(MemoryRegion::Scratchpad(off)) => {
                self.scratchpad[off..off + len].fill(0);
                true
            }
            Some(MemoryRegion::Vram(off)) => {
                self.vram[off..off + len].fill(0);
                true
            }
            Some(MemoryRegion::MainRam(off)) => {
                self.main_ram[off..off + len].fill(0);
                true
            }
            None => false,
        }
    }

    /// Extrae un frame RGBA8888 de 480x272 desde la VRAM o RAM activa para subirlo a OpenGL ES.
    /// Convierte automáticamente desde RGB565, RGBA5551, RGBA4444 o RGBA8888.
    pub fn copy_vram_rgba_480x272(&self, out_rgba: &mut [u8]) {
        let required = SCREEN_WIDTH * SCREEN_HEIGHT * 4;
        if out_rgba.len() < required {
            return;
        }

        let (mem, base) = if self.fb_in_main_ram {
            (&self.main_ram[..], self.fb_ram_offset)
        } else {
            (&self.vram[..], self.fb_vram_offset)
        };
        let stride = self.fb_stride.max(SCREEN_WIDTH);

        match self.fb_format {
            PixelFormat::Rgba8888 => {
                for y in 0..SCREEN_HEIGHT {
                    let src_row = base + y * stride * 4;
                    let dst_row = y * SCREEN_WIDTH * 4;
                    let row_bytes = SCREEN_WIDTH * 4;
                    if src_row + row_bytes <= mem.len() {
                        out_rgba[dst_row..dst_row + row_bytes]
                            .copy_from_slice(&mem[src_row..src_row + row_bytes]);
                    }
                }
            }
            PixelFormat::Rgb565 => {
                for y in 0..SCREEN_HEIGHT {
                    let src_row = base + y * stride * 2;
                    let dst_row = y * SCREEN_WIDTH * 4;
                    if src_row + SCREEN_WIDTH * 2 > mem.len() {
                        break;
                    }
                    for x in 0..SCREEN_WIDTH {
                        let s = src_row + x * 2;
                        let px = u16::from_le_bytes([mem[s], mem[s + 1]]);
                        let r = ((px & 0x001F) << 3) as u8;
                        let g = (((px >> 5) & 0x003F) << 2) as u8;
                        let b = (((px >> 11) & 0x001F) << 3) as u8;
                        let d = dst_row + x * 4;
                        out_rgba[d] = r | (r >> 5);
                        out_rgba[d + 1] = g | (g >> 6);
                        out_rgba[d + 2] = b | (b >> 5);
                        out_rgba[d + 3] = 0xFF;
                    }
                }
            }
            PixelFormat::Rgba5551 => {
                for y in 0..SCREEN_HEIGHT {
                    let src_row = base + y * stride * 2;
                    let dst_row = y * SCREEN_WIDTH * 4;
                    if src_row + SCREEN_WIDTH * 2 > mem.len() {
                        break;
                    }
                    for x in 0..SCREEN_WIDTH {
                        let s = src_row + x * 2;
                        let px = u16::from_le_bytes([mem[s], mem[s + 1]]);
                        let r = ((px & 0x001F) << 3) as u8;
                        let g = (((px >> 5) & 0x001F) << 3) as u8;
                        let b = (((px >> 10) & 0x001F) << 3) as u8;
                        let a = if (px & 0x8000) != 0 { 0xFF } else { 0x00 };
                        let d = dst_row + x * 4;
                        out_rgba[d] = r | (r >> 5);
                        out_rgba[d + 1] = g | (g >> 5);
                        out_rgba[d + 2] = b | (b >> 5);
                        out_rgba[d + 3] = a;
                    }
                }
            }
            PixelFormat::Rgba4444 => {
                for y in 0..SCREEN_HEIGHT {
                    let src_row = base + y * stride * 2;
                    let dst_row = y * SCREEN_WIDTH * 4;
                    if src_row + SCREEN_WIDTH * 2 > mem.len() {
                        break;
                    }
                    for x in 0..SCREEN_WIDTH {
                        let s = src_row + x * 2;
                        let px = u16::from_le_bytes([mem[s], mem[s + 1]]);
                        let r = ((px & 0x000F) * 17) as u8;
                        let g = (((px >> 4) & 0x000F) * 17) as u8;
                        let b = (((px >> 8) & 0x000F) * 17) as u8;
                        let a = (((px >> 12) & 0x000F) * 17) as u8;
                        let d = dst_row + x * 4;
                        out_rgba[d] = r;
                        out_rgba[d + 1] = g;
                        out_rgba[d + 2] = b;
                        out_rgba[d + 3] = a;
                    }
                }
            }
        }
    }

    /// Dibuja un patrón de diagnóstico en VRAM (`0x0400_0000`) cuando no hay game frame activo aún.
    pub fn draw_vram_diagnostic_frame(&mut self, tick: u32) {
        self.fb_in_main_ram = false;
        self.fb_vram_offset = 0;
        self.fb_stride = FB_STRIDE_PIXELS;
        self.fb_format = PixelFormat::Rgba8888;
        for y in 0..SCREEN_HEIGHT {
            for x in 0..SCREEN_WIDTH {
                let off = (y * FB_STRIDE_PIXELS + x) * 4;
                if off + 4 <= self.vram.len() {
                    let r = ((x as u32 + tick * 2) & 0xFF) as u8;
                    let g = ((y as u32 + tick) & 0xFF) as u8;
                    let b = 0x38u8;
                    self.vram[off] = r / 3 + 12;
                    self.vram[off + 1] = g / 2 + 24;
                    self.vram[off + 2] = b;
                    self.vram[off + 3] = 0xFF;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_scratchpad_vram_and_uncached_ram_mirrors() {
        let mut bus = MemoryBus::new();
        bus.write_u16(SCRATCHPAD_BASE + 16, 0xBEEF);
        assert_eq!(bus.read_u16(SCRATCHPAD_BASE + 16), 0xBEEF);

        bus.write_u32(VRAM_BASE + 64, 0x1122_3344);
        assert_eq!(bus.read_u32(0x4400_0040), 0x1122_3344);

        bus.write_u8(USER_MEMORY_BASE + 5, 0x7A);
        assert_eq!(bus.read_u8(0x8880_0005), 0x7A);
    }

    #[test]
    fn converts_rgb565_framebuffer_to_rgba8888() {
        let mut bus = MemoryBus::new();
        bus.set_framebuffer(VRAM_BASE, 512, PixelFormat::Rgb565);
        // Píxel rojo puro en RGB565 (bits 0..4 = 0x1F)
        bus.write_u16(VRAM_BASE, 0x001F);
        let mut rgba = vec![0u8; SCREEN_WIDTH * SCREEN_HEIGHT * 4];
        bus.copy_vram_rgba_480x272(&mut rgba);
        assert_eq!(rgba[0], 0xFF);
        assert_eq!(rgba[1], 0x00);
        assert_eq!(rgba[2], 0x00);
        assert_eq!(rgba[3], 0xFF);
    }
}
