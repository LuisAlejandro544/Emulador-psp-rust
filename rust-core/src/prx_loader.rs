//! Analizador de contenedores comerciales `~PSP` y motor de relocalizaciones MIPS para módulos PRX (`ET_SCE_RELEXEC`).
//! - Parsea la cabecera `~PSP` (nombre interno del módulo, tamaño ELF/PSP, entrada, `.bss`, atributos y compresión).
//! - Descomprime automáticamente payloads `~PSP` comprimidos (gzip/zlib) cuando no están protegidos por hardware.
//! - Aplica relocalizaciones MIPS (`SHT_REL` y `SHT_PRXRELOC` `0x700000A0` / `R_MIPS_32`, `R_MIPS_26`, `R_MIPS_HI16`, `R_MIPS_LO16`)
//!   y extrae tablas de exportación `.lib.ent` para enlazar dinámicamente módulos PRX.

use std::io::Read;
use flate2::read::{GzDecoder, ZlibDecoder};
use goblin::elf::Elf;
use serde::Serialize;

use crate::cpu::CpuCore;
use crate::error::{CoreError, CoreResult};

pub const ET_SCE_RELEXEC: u16 = 0xFFA0;
pub const SHT_REL: u32 = 9;
pub const SHT_PRXRELOC: u32 = 0x7000_00A0;

/// Metadatos extraídos de una cabecera `~PSP`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PspHeaderInfo {
    pub mod_name: String,
    pub mod_attribute: u16,
    pub comp_attribute: u16,
    pub is_compressed: bool,
    pub elf_size: u32,
    pub psp_size: u32,
    pub boot_entry: u32,
    pub modinfo_offset: u32,
    pub bss_size: u32,
    pub devkit_version: u32,
}

/// Resultado de desempaquetar un ejecutable ELF o contenedor `~PSP`.
pub enum UnwrappedBinary {
    Elf(Vec<u8>, Option<PspHeaderInfo>),
    EncryptedPsp(PspHeaderInfo),
}

/// Parsea la cabecera binaria `~PSP` (primeros 0x150 bytes).
pub fn inspect_psp_header(bytes: &[u8]) -> Option<PspHeaderInfo> {
    if bytes.len() < 0x150 || !bytes.starts_with(b"~PSP") {
        return None;
    }
    let mod_attribute = u16::from_le_bytes([bytes[0x04], bytes[0x05]]);
    let comp_attribute = u16::from_le_bytes([bytes[0x06], bytes[0x07]]);
    let raw_name = &bytes[0x0A..0x26];
    let nul = raw_name.iter().position(|&b| b == 0).unwrap_or(raw_name.len());
    let mod_name = String::from_utf8_lossy(&raw_name[..nul]).trim().to_string();

    let elf_size = u32::from_le_bytes(bytes[0x28..0x2C].try_into().unwrap());
    let psp_size = u32::from_le_bytes(bytes[0x2C..0x30].try_into().unwrap());
    let boot_entry = u32::from_le_bytes(bytes[0x30..0x34].try_into().unwrap());
    let modinfo_offset = u32::from_le_bytes(bytes[0x34..0x38].try_into().unwrap());
    let bss_size = u32::from_le_bytes(bytes[0x38..0x3C].try_into().unwrap());
    let devkit_version = u32::from_le_bytes(bytes[0x7C..0x80].try_into().unwrap());

    Some(PspHeaderInfo {
        mod_name: if mod_name.is_empty() { "module".into() } else { mod_name },
        mod_attribute,
        comp_attribute,
        is_compressed: (comp_attribute & 0x0001) != 0,
        elf_size,
        psp_size,
        boot_entry,
        modinfo_offset,
        bss_size,
        devkit_version,
    })
}

/// Inspecciona el binario recibido (`\x7FELF` o `~PSP`), descomprimiendo payloads gzip/zlib sin cifrado
/// o reportando metadatos detallados cuando el bloque requiere descifrado por hardware.
pub fn unwrap_psp_binary(bytes: &[u8]) -> CoreResult<UnwrappedBinary> {
    if bytes.starts_with(b"\x7FELF") {
        return Ok(UnwrappedBinary::Elf(bytes.to_vec(), None));
    }

    if let Some(info) = inspect_psp_header(bytes) {
        let payload = &bytes[0x150..];
        if payload.starts_with(b"\x7FELF") {
            return Ok(UnwrappedBinary::Elf(payload.to_vec(), Some(info)));
        }
        // Payload comprimido con gzip (0x1F 0x8B)
        if payload.starts_with(&[0x1F, 0x8B]) {
            let mut dec = GzDecoder::new(payload);
            let mut out = Vec::new();
            if dec.read_to_end(&mut out).is_ok() && out.starts_with(b"\x7FELF") {
                return Ok(UnwrappedBinary::Elf(out, Some(info)));
            }
        }
        // Payload comprimido con zlib (0x78)
        if payload.starts_with(&[0x78]) {
            let mut dec = ZlibDecoder::new(payload);
            let mut out = Vec::new();
            if dec.read_to_end(&mut out).is_ok() && out.starts_with(b"\x7FELF") {
                return Ok(UnwrappedBinary::Elf(out, Some(info)));
            }
        }
        return Ok(UnwrappedBinary::EncryptedPsp(info));
    }

    Err(CoreError::ElfLoad(
        "El archivo no contiene cabecera ELF32 ni contenedor ~PSP".into(),
    ))
}

/// Aplica relocalizaciones MIPS (`SHT_REL` y `SHT_PRXRELOC` `0x700000A0`) para módulos PRX relocalizables.
pub fn apply_mips_relocations(
    elf: &Elf<'_>,
    bytes: &[u8],
    base_bias: u32,
    cpu: &mut CpuCore,
) -> CoreResult<usize> {
    if base_bias == 0 && elf.header.e_type != ET_SCE_RELEXEC && elf.header.e_type != 1 {
        return Ok(0);
    }

    let ph_bases: Vec<u32> = elf
        .program_headers
        .iter()
        .map(|ph| (ph.p_vaddr as u32).wrapping_add(base_bias))
        .collect();

    let mut applied = 0usize;
    // Pares pendientes de R_MIPS_HI16: (vaddr, addend_base)
    let mut pending_hi16: Vec<(u32, u32)> = Vec::new();

    for sh in &elf.section_headers {
        if sh.sh_type != SHT_REL && sh.sh_type != SHT_PRXRELOC {
            continue;
        }
        let off = sh.sh_offset as usize;
        let size = sh.sh_size as usize;
        if off.saturating_add(size) > bytes.len() {
            continue;
        }
        let sec_data = &bytes[off..off + size];
        for entry in sec_data.chunks_exact(8) {
            let r_offset = u32::from_le_bytes(entry[0..4].try_into().unwrap());
            let r_info = u32::from_le_bytes(entry[4..8].try_into().unwrap());
            let r_type = r_info & 0xFF;

            let (ofs_base, addr_base) = if sh.sh_type == SHT_PRXRELOC {
                let ofs_idx = ((r_info >> 8) & 0xFF) as usize;
                let addr_idx = ((r_info >> 16) & 0xFF) as usize;
                (
                    ph_bases.get(ofs_idx).copied().unwrap_or(base_bias),
                    ph_bases.get(addr_idx).copied().unwrap_or(base_bias),
                )
            } else {
                (base_bias, base_bias)
            };

            let target_addr = r_offset.wrapping_add(ofs_base);
            let instr = cpu.memory.read_u32(target_addr);

            match r_type {
                // R_MIPS_NONE
                0 => {}
                // R_MIPS_16
                1 => {
                    let lo = (instr as i16 as i32).wrapping_add(addr_base as i32) as u16 as u32;
                    cpu.memory.write_u32(target_addr, (instr & 0xFFFF_0000) | lo);
                    applied += 1;
                }
                // R_MIPS_32
                2 => {
                    cpu.memory.write_u32(target_addr, instr.wrapping_add(addr_base));
                    applied += 1;
                }
                // R_MIPS_26 (J / JAL)
                4 => {
                    let jump_target = ((instr & 0x03FF_FFFF) << 2).wrapping_add(addr_base);
                    let patched = (instr & 0xFC00_0000) | ((jump_target >> 2) & 0x03FF_FFFF);
                    cpu.memory.write_u32(target_addr, patched);
                    applied += 1;
                }
                // R_MIPS_HI16
                5 => {
                    pending_hi16.push((target_addr, addr_base));
                }
                // R_MIPS_LO16
                6 => {
                    let lo_val = (instr as i16) as i32;
                    for (hi_addr, hi_base) in pending_hi16.drain(..) {
                        let hi_instr = cpu.memory.read_u32(hi_addr);
                        let hi_val = ((hi_instr & 0xFFFF) << 16) as i32;
                        let full = (hi_val.wrapping_add(lo_val) as u32).wrapping_add(hi_base);
                        let new_hi = (full.wrapping_add(0x8000) >> 16) & 0xFFFF;
                        cpu.memory.write_u32(hi_addr, (hi_instr & 0xFFFF_0000) | new_hi);
                        applied += 1;
                    }
                    let new_lo = (lo_val as u32).wrapping_add(addr_base) & 0xFFFF;
                    cpu.memory.write_u32(target_addr, (instr & 0xFFFF_0000) | new_lo);
                    applied += 1;
                }
                _ => {}
            }
        }
    }

    Ok(applied)
}

/// Exportación resuelta desde la sección `.lib.ent` de un módulo PRX.
#[derive(Debug, Clone)]
pub struct PrxExport {
    pub library: String,
    pub nid: u32,
    pub func_addr: u32,
}

/// Lee las exportaciones de funciones en `.lib.ent` para enlazar módulos PRX dinámicos.
pub fn parse_lib_ent_exports(elf: &Elf<'_>, base_bias: u32, cpu: &CpuCore) -> Vec<PrxExport> {
    let mut exports = Vec::new();
    for sh in &elf.section_headers {
        let Some(name) = elf.shdr_strtab.get_at(sh.sh_name) else {
            continue;
        };
        if name != ".lib.ent" {
            continue;
        }
        let sec_addr = (sh.sh_addr as u32).wrapping_add(base_bias);
        let sec_size = sh.sh_size as u32;
        let mut cursor = 0u32;

        while cursor + 16 <= sec_size {
            let entry_addr = sec_addr.wrapping_add(cursor);
            let lib_name_ptr = cpu.memory.read_u32(entry_addr);
            let len_words = cpu.memory.read_u8(entry_addr.wrapping_add(8)).max(4) as u32;
            let var_count = cpu.memory.read_u8(entry_addr.wrapping_add(9)) as u32;
            let func_count = cpu.memory.read_u16(entry_addr.wrapping_add(10)) as u32;
            let entry_table_ptr = cpu.memory.read_u32(entry_addr.wrapping_add(12));

            let lib_name = if lib_name_ptr != 0 {
                cpu.memory.read_cstr(lib_name_ptr.wrapping_add(base_bias), 64)
            } else {
                "syslib".into()
            };

            if entry_table_ptr != 0 && func_count > 0 {
                let table_base = entry_table_ptr.wrapping_add(base_bias);
                let total_entries = func_count + var_count;
                for idx in 0..func_count {
                    let nid = cpu.memory.read_u32(table_base.wrapping_add(idx * 4));
                    let func_addr = cpu
                        .memory
                        .read_u32(table_base.wrapping_add((total_entries + idx) * 4))
                        .wrapping_add(base_bias);
                    exports.push(PrxExport {
                        library: lib_name.clone(),
                        nid,
                        func_addr,
                    });
                }
            }

            cursor = cursor.saturating_add(len_words * 4);
        }
    }
    exports
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    #[test]
    fn inspects_encrypted_psp_and_decompresses_gzip_psp() {
        let mut psp = vec![0u8; 0x160];
        psp[0..4].copy_from_slice(b"~PSP");
        psp[0x06..0x08].copy_from_slice(&1u16.to_le_bytes());
        psp[0x0A..0x12].copy_from_slice(b"takeover");
        psp[0x28..0x2C].copy_from_slice(&0x1000u32.to_le_bytes());

        let UnwrappedBinary::EncryptedPsp(info) = unwrap_psp_binary(&psp).unwrap() else {
            panic!("expected EncryptedPsp");
        };
        assert_eq!(info.mod_name, "takeover");
        assert!(info.is_compressed);
        assert_eq!(info.elf_size, 0x1000);

        // Ahora probar ~PSP con payload gzip válido
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(b"\x7FELF_DEMO_PAYLOAD").unwrap();
        let gz = enc.finish().unwrap();

        let mut psp_gz = vec![0u8; 0x150];
        psp_gz[0..4].copy_from_slice(b"~PSP");
        psp_gz[0x0A..0x11].copy_from_slice(b"prx_mod");
        psp_gz.extend_from_slice(&gz);

        let UnwrappedBinary::Elf(unwrapped, maybe_info) = unwrap_psp_binary(&psp_gz).unwrap() else {
            panic!("expected decompressed ELF");
        };
        assert!(unwrapped.starts_with(b"\x7FELF"));
        assert_eq!(maybe_info.unwrap().mod_name, "prx_mod");
    }
}
