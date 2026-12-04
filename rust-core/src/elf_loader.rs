//! Cargador de ejecutables ELF32 MIPS y módulos relocalizables PRX (`ET_SCE_RELEXEC`).
//! - Desempaqueta contenedores `~PSP` mediante `prx_loader` (detectando binarios cifrados o comprimidos).
//! - Mapea segmentos `PT_LOAD` en `MemoryBus`, limpia `.bss` y aplica relocalizaciones `SHT_REL`/`SHT_PRXRELOC`.
//! - Configura `$gp` desde `.rodata.sceModuleInfo`, registra exportaciones `.lib.ent`
//!   y resuelve stubs `.lib.stub` hacia funciones PRX exportadas o syscalls HLE.

use goblin::elf::Elf;
use goblin::elf::header::EM_MIPS;
use goblin::elf::program_header::PT_LOAD;
use serde::Serialize;

use crate::cpu::CpuCore;
use crate::error::{CoreError, CoreResult};
use crate::hle::HleState;
use crate::memory::{MAIN_RAM_BASE, USER_MEMORY_BASE};
use crate::prx_loader::{
    ET_SCE_RELEXEC, UnwrappedBinary, apply_mips_relocations, parse_lib_ent_exports,
    rebase_prx_vaddr, resolve_prx_ptr, unwrap_psp_binary,
};

/// Resumen devuelto a Kotlin al cargar un ejecutable ELF32 / PRX en la memoria del emulador.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedElfReport {
    pub loaded: bool,
    pub encrypted: bool,
    pub entry_point: String,
    pub segments_loaded: usize,
    pub total_bytes_mapped: usize,
    pub stubs_resolved: usize,
    pub message: String,
}

/// Resultado de cargar un módulo PRX secundario vía `sceKernelLoadModule`.
#[derive(Debug, Clone)]
pub struct LoadedPrxInfo {
    pub name: String,
    pub entry_pc: u32,
    pub gp: u32,
    pub base_addr: u32,
    pub end_addr: u32,
    pub modinfo_addr: u32,
    pub stubs_resolved: usize,
    pub relocations_applied: usize,
}

/// Calcula el tamaño exacto en RAM que requiere un ELF32/PRX (segmentos `PT_LOAD` + `.bss`)
/// antes de reservar el bloque con `alloc_raw` en `ModuleMgrForUser`.
pub fn inspect_prx_memory_span(bytes: &[u8]) -> CoreResult<u32> {
    let elf_bytes = match unwrap_psp_binary(bytes)? {
        UnwrappedBinary::Elf(raw, _) => raw,
        UnwrappedBinary::EncryptedPsp(info) => {
            return Err(CoreError::ElfLoad(format!(
                "Módulo PRX '{}' cifrado (~PSP tag=0x{:08X}, mode=0x{:02X})",
                info.mod_name, info.tag, info.decrypt_mode
            )));
        }
    };
    let elf = Elf::parse(&elf_bytes)
        .map_err(|e| CoreError::ElfLoad(format!("Error inspeccionando span PRX: {e}")))?;

    let mut min_vaddr = u32::MAX;
    let mut max_end = 0u32;
    for ph in &elf.program_headers {
        if ph.p_type != PT_LOAD {
            continue;
        }
        let vaddr = ph.p_vaddr as u32;
        let end = vaddr.saturating_add(ph.p_memsz as u32);
        min_vaddr = min_vaddr.min(vaddr);
        max_end = max_end.max(end);
    }

    let raw_span = if min_vaddr == u32::MAX {
        0x10_000u32
    } else {
        max_end.saturating_sub(min_vaddr).max(0x1000)
    };
    Ok((raw_span + 0x0FFF) & !0x0FFF)
}

/// Carga un ejecutable ELF32 en `CpuCore` sin resolver HLE externo (compatibilidad con tests).
pub fn load_elf32_into_cpu(bytes: &[u8], cpu: &mut CpuCore) -> CoreResult<LoadedElfReport> {
    let mut dummy_hle = HleState::new();
    load_elf32_with_hle(bytes, cpu, &mut dummy_hle)
}

/// Carga un ejecutable principal (`BOOT.BIN` / `DATA.PSP` / `EBOOT.BIN`), aplica relocalizaciones PRX
/// si es `ET_SCE_RELEXEC` y enlaza sus stubs hacia `HleState`.
pub fn load_elf32_with_hle(
    bytes: &[u8],
    cpu: &mut CpuCore,
    hle: &mut HleState,
) -> CoreResult<LoadedElfReport> {
    if bytes.len() < 52 {
        return Err(CoreError::ElfLoad("Archivo binario demasiado pequeño para ser ELF32".into()));
    }

    let (elf_bytes, psp_info) = match unwrap_psp_binary(bytes)? {
        UnwrappedBinary::Elf(raw, info) => (raw, info),
        UnwrappedBinary::EncryptedPsp(info) => {
            log::warn!(
                "~PSP cifrado bloqueando arranque: name='{}' tag=0x{:08X} mode=0x{:02X} elfSize={} pspSize={} sdk=0x{:08X}",
                info.mod_name,
                info.tag,
                info.decrypt_mode,
                info.elf_size,
                info.psp_size,
                info.devkit_version
            );
            return Ok(LoadedElfReport {
                loaded: false,
                encrypted: true,
                entry_point: format!("0x{:08X}", info.boot_entry),
                segments_loaded: 0,
                total_bytes_mapped: 0,
                stubs_resolved: 0,
                message: format!(
                    "Módulo ~PSP cifrado '{}' (tag 0x{:08X}, modo 0x{:02X}, ELF {} B, SDK 0x{:08X}). Configura kirk_keys.json o usa BOOT.BIN descifrado.",
                    info.mod_name, info.tag, info.decrypt_mode, info.elf_size, info.devkit_version
                ),
            });
        }
    };

    let elf = Elf::parse(&elf_bytes)
        .map_err(|e| CoreError::ElfLoad(format!("Error parseando ELF32 con goblin: {e}")))?;

    if elf.is_64 || !elf.little_endian {
        return Err(CoreError::ElfLoad("Solo se admiten ejecutables ELF32 little-endian".into()));
    }

    if elf.header.e_machine != EM_MIPS {
        return Err(CoreError::ElfLoad(format!(
            "Arquitectura ELF inválida ({}); se esperaba EM_MIPS",
            elf.header.e_machine
        )));
    }

    let is_prx = elf.header.e_type == ET_SCE_RELEXEC || elf.header.e_type == 1;
    let base_bias: u32 = if is_prx || (elf.entry as u32) < MAIN_RAM_BASE {
        USER_MEMORY_BASE
    } else {
        0
    };

    let raw_entry = elf.entry as u32;
    let entry_pc = if is_prx && raw_entry != u32::MAX {
        rebase_prx_vaddr(raw_entry, base_bias)
    } else {
        resolve_prx_ptr(raw_entry, base_bias)
    };
    cpu.memory.reset();
    cpu.reset(entry_pc);

    let (segments_loaded, total_bytes_mapped, highest_end) =
        map_program_segments(&elf, &elf_bytes, base_bias, cpu)?;

    let relocs_applied = apply_mips_relocations(&elf, &elf_bytes, base_bias, cpu)?;
    hle.reset(highest_end);

    if let Some(gp) = extract_module_gp(&elf, base_bias, cpu) {
        cpu.set_reg(28, gp);
    }

    // Registrar exportaciones .lib.ent y enlazar stubs .lib.stub
    let exports = parse_lib_ent_exports(&elf, base_bias, cpu);
    hle.register_prx_exports(exports);
    let stubs_resolved = patch_elf_stubs(&elf, base_bias, cpu, hle);

    cpu.invalidate_icache();
    cpu.memory.draw_vram_diagnostic_frame(1);

    let tag = psp_info
        .as_ref()
        .map(|i| format!("~PSP->{}", i.mod_name))
        .unwrap_or_else(|| if is_prx { "PRX".into() } else { "ELF32".into() });

    log::info!(
        "Ejecutable {tag} mapeado: entry=0x{entry_pc:08X} end=0x{highest_end:08X} segs={segments_loaded} relocs={relocs_applied} stubs={stubs_resolved}"
    );

    Ok(LoadedElfReport {
        loaded: true,
        encrypted: false,
        entry_point: format!("0x{entry_pc:08X}"),
        segments_loaded,
        total_bytes_mapped,
        stubs_resolved,
        message: format!(
            "{tag} MIPS cargado ({segments_loaded} segs, {relocs_applied} relocs, {stubs_resolved} stubs, PC=0x{entry_pc:08X})"
        ),
    })
}

/// Carga un módulo `.prx` dinámico en `load_addr` para `sceKernelLoadModule` / `sceKernelStartModule`.
pub fn load_prx_module(
    bytes: &[u8],
    load_addr: u32,
    cpu: &mut CpuCore,
    hle: &mut HleState,
) -> CoreResult<LoadedPrxInfo> {
    let (elf_bytes, psp_info) = match unwrap_psp_binary(bytes)? {
        UnwrappedBinary::Elf(raw, info) => (raw, info),
        UnwrappedBinary::EncryptedPsp(info) => {
            return Err(CoreError::ElfLoad(format!(
                "Módulo PRX '{}' cifrado con ~PSP (tag=0x{:08X}, mode=0x{:02X})",
                info.mod_name, info.tag, info.decrypt_mode
            )));
        }
    };

    let elf = Elf::parse(&elf_bytes)
        .map_err(|e| CoreError::ElfLoad(format!("Error parseando PRX con goblin: {e}")))?;

    if elf.is_64 || !elf.little_endian || elf.header.e_machine != EM_MIPS {
        return Err(CoreError::ElfLoad("Módulo PRX no es ELF32 MIPS little-endian".into()));
    }

    let base_bias = if elf.header.e_type == ET_SCE_RELEXEC || (elf.entry as u32) < MAIN_RAM_BASE {
        load_addr
    } else {
        0
    };

    let (_, _, highest_end) = map_program_segments(&elf, &elf_bytes, base_bias, cpu)?;
    let relocations_applied = apply_mips_relocations(&elf, &elf_bytes, base_bias, cpu)?;
    let gp = extract_module_gp(&elf, base_bias, cpu).unwrap_or(cpu.regs[28]);
    let modinfo_addr = extract_module_info_addr(&elf, base_bias).unwrap_or(0);

    let exports = parse_lib_ent_exports(&elf, base_bias, cpu);
    let export_count = exports.len();
    hle.register_prx_exports(exports);
    let stubs_resolved = patch_elf_stubs(&elf, base_bias, cpu, hle);
    cpu.invalidate_icache();

    let name = psp_info
        .map(|i| i.mod_name)
        .unwrap_or_else(|| format!("prx_0x{load_addr:08X}"));
    let raw_entry = elf.entry as u32;
    let entry_pc = if raw_entry == u32::MAX {
        0
    } else {
        rebase_prx_vaddr(raw_entry, base_bias)
    };

    log::info!(
        "PRX '{name}' cargado en 0x{load_addr:08X}..0x{highest_end:08X}: entry=0x{entry_pc:08X} gp=0x{gp:08X} exports={export_count} stubs={stubs_resolved} relocs={relocations_applied}"
    );

    Ok(LoadedPrxInfo {
        name,
        entry_pc,
        gp,
        base_addr: if base_bias != 0 { base_bias } else { load_addr },
        end_addr: highest_end,
        modinfo_addr,
        stubs_resolved,
        relocations_applied,
    })
}

fn extract_module_info_addr(elf: &Elf<'_>, base_bias: u32) -> Option<u32> {
    for sh in &elf.section_headers {
        if let Some(sec_name) = elf.shdr_strtab.get_at(sh.sh_name)
            && sec_name == ".rodata.sceModuleInfo"
        {
            return Some(rebase_prx_vaddr(sh.sh_addr as u32, base_bias));
        }
    }
    None
}

fn map_program_segments(
    elf: &Elf<'_>,
    elf_bytes: &[u8],
    base_bias: u32,
    cpu: &mut CpuCore,
) -> CoreResult<(usize, usize, u32)> {
    let mut segments_loaded = 0usize;
    let mut total_bytes_mapped = 0usize;
    let mut highest_end = base_bias.max(USER_MEMORY_BASE).saturating_add(0x1000);

    for ph in &elf.program_headers {
        if ph.p_type != PT_LOAD {
            continue;
        }
        let vaddr = rebase_prx_vaddr(ph.p_vaddr as u32, base_bias);
        let file_off = ph.p_offset as usize;
        let file_sz = ph.p_filesz as usize;
        let mem_sz = ph.p_memsz as usize;

        if file_off.saturating_add(file_sz) > elf_bytes.len() {
            return Err(CoreError::ElfLoad("Segmento PT_LOAD fuera del tamaño del archivo".into()));
        }

        let seg_slice = &elf_bytes[file_off..file_off + file_sz];
        if !cpu.memory.write_bytes(vaddr, seg_slice) {
            return Err(CoreError::ElfLoad(format!(
                "Segmento en 0x{vaddr:08X} fuera del mapa de memoria"
            )));
        }

        if mem_sz > file_sz {
            let bss_addr = vaddr.wrapping_add(file_sz as u32);
            cpu.memory.zero_bytes(bss_addr, mem_sz - file_sz);
        }

        highest_end = highest_end.max(vaddr.wrapping_add(mem_sz as u32));
        segments_loaded += 1;
        total_bytes_mapped += mem_sz;
    }

    Ok((segments_loaded, total_bytes_mapped, highest_end))
}

fn extract_module_gp(elf: &Elf<'_>, base_bias: u32, cpu: &CpuCore) -> Option<u32> {
    for sh in &elf.section_headers {
        if let Some(sec_name) = elf.shdr_strtab.get_at(sh.sh_name)
            && sec_name == ".rodata.sceModuleInfo"
            && sh.sh_size >= 0x28
        {
            let info_addr = rebase_prx_vaddr(sh.sh_addr as u32, base_bias);
            let gp = cpu.memory.read_u32(info_addr.wrapping_add(0x24));
            if gp != 0 {
                return Some(resolve_prx_ptr(gp, base_bias));
            }
        }
    }
    None
}

fn patch_elf_stubs(
    elf: &Elf<'_>,
    base_bias: u32,
    cpu: &mut CpuCore,
    hle: &mut HleState,
) -> usize {
    let mut stubs_resolved = 0usize;
    for sh in &elf.section_headers {
        let Some(sec_name) = elf.shdr_strtab.get_at(sh.sh_name) else {
            continue;
        };
        if sec_name != ".lib.stub" {
            continue;
        }
        let sec_addr = rebase_prx_vaddr(sh.sh_addr as u32, base_bias);
        let sec_size = sh.sh_size as u32;
        let mut cursor = 0u32;

        while cursor + 20 <= sec_size {
            let entry_addr = sec_addr.wrapping_add(cursor);
            let name_ptr = cpu.memory.read_u32(entry_addr);
            let len_words = cpu.memory.read_u8(entry_addr.wrapping_add(8));
            let stub_count = cpu.memory.read_u16(entry_addr.wrapping_add(10)) as u32;
            let nid_table = cpu.memory.read_u32(entry_addr.wrapping_add(12));
            let stub_table = cpu.memory.read_u32(entry_addr.wrapping_add(16));

            let entry_bytes = (len_words.max(5) as u32) * 4;
            if name_ptr != 0 && nid_table != 0 && stub_table != 0 && stub_count > 0 {
                let resolved_name = resolve_prx_ptr(name_ptr, base_bias);
                let lib_name = cpu.memory.read_cstr(resolved_name, 64);
                let nid_base = resolve_prx_ptr(nid_table, base_bias);
                let stub_base = resolve_prx_ptr(stub_table, base_bias);

                for idx in 0..stub_count {
                    let nid = cpu.memory.read_u32(nid_base.wrapping_add(idx * 4));
                    let stub_addr = stub_base.wrapping_add(idx * 8);

                    if let Some(target_fn) = hle.lookup_prx_export(&lib_name, nid) {
                        // Trampolín directo hacia función exportada por un PRX en RAM: j target_fn; nop
                        let j_instr = 0x0800_0000 | ((target_fn >> 2) & 0x03FF_FFFF);
                        cpu.memory.write_u32(stub_addr, j_instr);
                        cpu.memory.write_u32(stub_addr.wrapping_add(4), 0);
                    } else {
                        let sys_id = hle.register_stub(lib_name.clone(), nid, stub_addr);
                        cpu.memory.write_u32(stub_addr, 0x03E0_0008);
                        cpu.memory.write_u32(
                            stub_addr.wrapping_add(4),
                            ((sys_id & 0x000F_FFFF) << 6) | 0x0C,
                        );
                    }
                    stubs_resolved += 1;
                }
            }

            cursor = cursor.saturating_add(entry_bytes);
        }
    }
    stubs_resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_minimal_mips_elf32(entry: u32, code_words: &[u32]) -> Vec<u8> {
        let ehdr_size = 52u32;
        let phdr_size = 32u32;
        let code_offset = ehdr_size + phdr_size;
        let code_len = (code_words.len() * 4) as u32;

        let mut elf = vec![0u8; (code_offset + code_len) as usize];
        elf[0..4].copy_from_slice(b"\x7FELF");
        elf[4] = 1;
        elf[5] = 1;
        elf[6] = 1;
        elf[16..18].copy_from_slice(&2u16.to_le_bytes());
        elf[18..20].copy_from_slice(&8u16.to_le_bytes());
        elf[20..24].copy_from_slice(&1u32.to_le_bytes());
        elf[24..28].copy_from_slice(&entry.to_le_bytes());
        elf[28..32].copy_from_slice(&ehdr_size.to_le_bytes());
        elf[40..42].copy_from_slice(&(ehdr_size as u16).to_le_bytes());
        elf[42..44].copy_from_slice(&(phdr_size as u16).to_le_bytes());
        elf[44..46].copy_from_slice(&1u16.to_le_bytes());

        let ph = &mut elf[52..84];
        ph[0..4].copy_from_slice(&1u32.to_le_bytes());
        ph[4..8].copy_from_slice(&code_offset.to_le_bytes());
        ph[8..12].copy_from_slice(&entry.to_le_bytes());
        ph[12..16].copy_from_slice(&entry.to_le_bytes());
        ph[16..20].copy_from_slice(&code_len.to_le_bytes());
        ph[20..24].copy_from_slice(&(code_len + 16).to_le_bytes());
        ph[24..28].copy_from_slice(&7u32.to_le_bytes());
        ph[28..32].copy_from_slice(&4u32.to_le_bytes());

        for (i, word) in code_words.iter().enumerate() {
            let off = code_offset as usize + i * 4;
            elf[off..off + 4].copy_from_slice(&word.to_le_bytes());
        }
        elf
    }

    #[test]
    fn loads_and_executes_minimal_mips_elf32() {
        let entry = USER_MEMORY_BASE;
        let words = [
            0x2402_004D, // addiu $v0, $zero, 77
            0x0000_000C, // syscall
        ];
        let elf_bytes = build_minimal_mips_elf32(entry, &words);
        let mut cpu = CpuCore::new();
        let report = load_elf32_into_cpu(&elf_bytes, &mut cpu).expect("load elf32");

        assert!(report.loaded);
        assert_eq!(report.segments_loaded, 1);
        assert_eq!(cpu.pc, entry);

        while !cpu.halted && cpu.cycles < 16 {
            cpu.step();
        }
        assert!(cpu.halted);
        assert_eq!(cpu.regs[2], 77);
    }

    #[test]
    fn detects_encrypted_psp_header_with_metadata() {
        let mut fake = vec![0u8; 0x160];
        fake[0..4].copy_from_slice(b"~PSP");
        fake[0x0A..0x14].copy_from_slice(b"game_eboot");
        let mut cpu = CpuCore::new();
        let report = load_elf32_into_cpu(&fake, &mut cpu).expect("should report encrypted");
        assert!(!report.loaded);
        assert!(report.encrypted);
        assert!(report.message.contains("game_eboot"));
    }

    #[test]
    fn prx_relocated_stub_tables_are_not_double_biased() {
        // Construye un PRX ET_SCE_RELEXEC mínimo con .lib.stub relocalizado por SHT_PRXRELOC (R_MIPS_32)
        // Layout en segmento PT_LOAD (vaddr 0x0):
        //   0x00..0x08: stub code (2 palabras)
        //   0x08..0x18: nombre "sceUmdUser\0"
        //   0x18..0x1C: nid_table [0x46EBB729]
        //   0x20..0x34: .lib.stub entry (20 bytes)
        let mut seg = vec![0u8; 0x40];
        seg[0x08..0x13].copy_from_slice(b"sceUmdUser\0");
        seg[0x18..0x1C].copy_from_slice(&0x46EB_B729u32.to_le_bytes());
        // .lib.stub en 0x20: name_ptr=0x08, len=5, count=1, nid=0x18, stub=0x00
        seg[0x20..0x24].copy_from_slice(&0x08u32.to_le_bytes());
        seg[0x28] = 5;
        seg[0x2A..0x2C].copy_from_slice(&1u16.to_le_bytes());
        seg[0x2C..0x30].copy_from_slice(&0x18u32.to_le_bytes());
        seg[0x30..0x34].copy_from_slice(&0x00u32.to_le_bytes());

        // Relocalizaciones SHT_PRXRELOC para name_ptr (0x20), nid_table (0x2C) y stub_table (0x30)
        let mut relocs = Vec::new();
        for r_off in [0x20u32, 0x2Cu32, 0x30u32] {
            relocs.extend_from_slice(&r_off.to_le_bytes());
            relocs.extend_from_slice(&2u32.to_le_bytes()); // R_MIPS_32, ofs_idx=0, addr_idx=0
        }

        let shstrtab = b"\0.lib.stub\0.rel.lib.stub\0.shstrtab\0";
        let ehdr_size = 52u32;
        let phdr_size = 32u32;
        let seg_off = ehdr_size + phdr_size;
        let rel_off = seg_off + seg.len() as u32;
        let str_off = rel_off + relocs.len() as u32;
        let shdr_off = str_off + shstrtab.len() as u32;

        let mut prx = vec![0u8; (shdr_off + 4 * 40) as usize];
        prx[0..4].copy_from_slice(b"\x7FELF");
        prx[4] = 1;
        prx[5] = 1;
        prx[6] = 1;
        prx[16..18].copy_from_slice(&ET_SCE_RELEXEC.to_le_bytes());
        prx[18..20].copy_from_slice(&8u16.to_le_bytes());
        prx[20..24].copy_from_slice(&1u32.to_le_bytes());
        prx[24..28].copy_from_slice(&0u32.to_le_bytes());
        prx[28..32].copy_from_slice(&ehdr_size.to_le_bytes());
        prx[32..36].copy_from_slice(&shdr_off.to_le_bytes());
        prx[40..42].copy_from_slice(&(ehdr_size as u16).to_le_bytes());
        prx[42..44].copy_from_slice(&(phdr_size as u16).to_le_bytes());
        prx[44..46].copy_from_slice(&1u16.to_le_bytes());
        prx[46..48].copy_from_slice(&40u16.to_le_bytes());
        prx[48..50].copy_from_slice(&4u16.to_le_bytes());
        prx[50..52].copy_from_slice(&3u16.to_le_bytes());

        let ph = &mut prx[52..84];
        ph[0..4].copy_from_slice(&1u32.to_le_bytes());
        ph[4..8].copy_from_slice(&seg_off.to_le_bytes());
        ph[16..20].copy_from_slice(&(seg.len() as u32).to_le_bytes());
        ph[20..24].copy_from_slice(&(seg.len() as u32).to_le_bytes());
        ph[24..28].copy_from_slice(&7u32.to_le_bytes());
        ph[28..32].copy_from_slice(&4u32.to_le_bytes());

        prx[seg_off as usize..rel_off as usize].copy_from_slice(&seg);
        prx[rel_off as usize..str_off as usize].copy_from_slice(&relocs);
        prx[str_off as usize..shdr_off as usize].copy_from_slice(shstrtab);

        let write_sh = |buf: &mut [u8], idx: usize, name: u32, ty: u32, addr: u32, off: u32, sz: u32| {
            let s = shdr_off as usize + idx * 40;
            buf[s..s + 4].copy_from_slice(&name.to_le_bytes());
            buf[s + 4..s + 8].copy_from_slice(&ty.to_le_bytes());
            buf[s + 12..s + 16].copy_from_slice(&addr.to_le_bytes());
            buf[s + 16..s + 20].copy_from_slice(&off.to_le_bytes());
            buf[s + 20..s + 24].copy_from_slice(&sz.to_le_bytes());
        };
        write_sh(&mut prx, 1, 1, 1, 0x20, seg_off + 0x20, 20);
        write_sh(&mut prx, 2, 11, crate::prx_loader::SHT_PRXRELOC, 0, rel_off, relocs.len() as u32);
        write_sh(&mut prx, 3, 25, 3, 0, str_off, shstrtab.len() as u32);

        let mut cpu = CpuCore::new();
        let mut hle = HleState::new();
        let rep = load_elf32_with_hle(&prx, &mut cpu, &mut hle).expect("load prx");
        assert!(rep.loaded);
        assert_eq!(rep.stubs_resolved, 1);
        assert_eq!(cpu.memory.read_u32(USER_MEMORY_BASE), 0x03E0_0008);
    }
}
