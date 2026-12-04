//! Analizador, descifrador Kirk (`~PSP`) y motor de relocalizaciones MIPS para módulos PRX (`ET_SCE_RELEXEC`).
//! - Parsea la cabecera `~PSP` (nombre interno, tamaño ELF/PSP, entrada, `.bss`, `decrypt_mode`, `tag` y compresión).
//! - Implementa motor criptográfico Kirk en Rust puro (AES-128-ECB/CBC, AES-128-CMAC RFC 4493, SHA-1,
//!   comandos CMD1/CMD4/CMD7, descrambled de cabecera `~PSP` por `tag` y registro configurable de claves).
//! - Descomprime payloads `~PSP` en gzip, zlib o RLZ cuando están sin cifrar o tras descifrado Kirk.
//! - Aplica relocalizaciones MIPS (`SHT_REL` y `SHT_PRXRELOC` `0x700000A0`: `R_MIPS_16/32/26/HI16/LO16/GPREL16`)
//!   y extrae `.lib.ent` evitando la doble suma de `base_bias` sobre punteros ya relocalizados.

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Mutex, OnceLock};

use flate2::read::{GzDecoder, ZlibDecoder};
use goblin::elf::Elf;
use serde::{Deserialize, Serialize};

use crate::cpu::CpuCore;
use crate::error::{CoreError, CoreResult};
use crate::memory::MAIN_RAM_BASE;

pub const ET_SCE_RELEXEC: u16 = 0xFFA0;
pub const SHT_REL: u32 = 9;
pub const SHT_PRXRELOC: u32 = 0x7000_00A0;

const KIRK_CMD_DECRYPT_PRIVATE: u32 = 1;
const KIRK_CMD_ENCRYPT_IV_0: u32 = 4;
const KIRK_CMD_ENCRYPT_IV_FUSE: u32 = 5;
const KIRK_CMD_DECRYPT_IV_0: u32 = 7;
const KIRK_CMD_DECRYPT_IV_FUSE: u32 = 8;
const KIRK_CMD_PRIV_SIGN_CHECK: u32 = 10;
const KIRK_CMD_SHA1_HASH: u32 = 11;
const KIRK_CMD_PRNG: u32 = 14;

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
    pub decrypt_mode: u8,
    pub tag: u32,
}

/// Resultado de desempaquetar un ejecutable ELF o contenedor `~PSP`.
pub enum UnwrappedBinary {
    Elf(Vec<u8>, Option<PspHeaderInfo>),
    EncryptedPsp(PspHeaderInfo),
}

/// Entrada de clave para un `tag` `~PSP` específico suministrado por configuración externa.
#[derive(Debug, Clone)]
pub struct PrxTagKey {
    pub tag: u32,
    pub key: [u8; 16],
    pub code: u8,
    pub tag_type: u8,
    pub xor_seed: Option<[u8; 16]>,
}

/// Regla de clave por `decrypt_mode` usada como respaldo si un `tag` exacto no fue listado.
#[derive(Debug, Clone)]
pub struct ModeKeyRule {
    pub decrypt_mode: u8,
    pub key: [u8; 16],
    pub code: u8,
    pub tag_type: u8,
    pub xor_seed: Option<[u8; 16]>,
}

/// Estado del motor criptográfico Kirk (AES-128-CBC / CMAC / SHA-1 + slots + tags `~PSP`).
#[derive(Debug, Default)]
pub struct KirkEngine {
    pub cmd1_master_key: Option<[u8; 16]>,
    pub fuse_id: [u8; 16],
    pub key_slots: HashMap<u32, [u8; 16]>,
    pub prx_tags: HashMap<u32, PrxTagKey>,
    pub mode_keys: HashMap<u8, ModeKeyRule>,
    pub prng_state: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KirkConfigJson {
    cmd1_master_key: Option<String>,
    fuse_id: Option<String>,
    #[serde(default)]
    key_slots: HashMap<String, String>,
    #[serde(default)]
    prx_tags: Vec<PrxTagJson>,
    #[serde(default)]
    mode_keys: Vec<ModeKeyJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrxTagJson {
    tag: String,
    key: String,
    #[serde(default)]
    code: u8,
    #[serde(default)]
    tag_type: u8,
    xor_seed: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModeKeyJson {
    decrypt_mode: String,
    key: String,
    #[serde(default)]
    code: u8,
    #[serde(default)]
    tag_type: u8,
    xor_seed: Option<String>,
}

static GLOBAL_KIRK: OnceLock<Mutex<KirkEngine>> = OnceLock::new();

fn global_kirk() -> &'static Mutex<KirkEngine> {
    GLOBAL_KIRK.get_or_init(|| Mutex::new(KirkEngine::default()))
}

/// Registra claves Kirk / tags `~PSP` desde JSON externo (sin almacenar claves propietarias en el código).
pub fn configure_kirk_keys_json(json_str: &str) -> Result<usize, String> {
    let parsed: KirkConfigJson =
        serde_json::from_str(json_str).map_err(|e| format!("JSON de claves Kirk inválido: {e}"))?;
    let mut guard = global_kirk()
        .lock()
        .map_err(|_| "No se pudo bloquear KirkEngine".to_string())?;

    let mut count = 0usize;
    if let Some(ref master_hex) = parsed.cmd1_master_key {
        let key = parse_hex_16(master_hex)?;
        guard.cmd1_master_key = Some(key);
        count += 1;
    }
    if let Some(ref fuse_hex) = parsed.fuse_id {
        guard.fuse_id = parse_hex_16(fuse_hex)?;
        count += 1;
    }
    for (slot_str, hex_key) in parsed.key_slots {
        let slot = parse_hex_or_dec_u32(&slot_str)?;
        let key = parse_hex_16(&hex_key)?;
        guard.key_slots.insert(slot, key);
        count += 1;
    }
    for entry in parsed.prx_tags {
        let tag = parse_hex_or_dec_u32(&entry.tag)?;
        let key = parse_hex_16(&entry.key)?;
        let xor_seed = match entry.xor_seed {
            Some(ref s) if !s.trim().is_empty() => Some(parse_hex_16(s)?),
            _ => None,
        };
        guard.prx_tags.insert(
            tag,
            PrxTagKey {
                tag,
                key,
                code: entry.code,
                tag_type: entry.tag_type,
                xor_seed,
            },
        );
        count += 1;
    }
    for rule in parsed.mode_keys {
        let mode_val = parse_hex_or_dec_u32(&rule.decrypt_mode)? as u8;
        let key = parse_hex_16(&rule.key)?;
        let xor_seed = match rule.xor_seed {
            Some(ref s) if !s.trim().is_empty() => Some(parse_hex_16(s)?),
            _ => None,
        };
        guard.mode_keys.insert(
            mode_val,
            ModeKeyRule {
                decrypt_mode: mode_val,
                key,
                code: rule.code,
                tag_type: rule.tag_type,
                xor_seed,
            },
        );
        count += 1;
    }
    Ok(count)
}

pub fn kirk_has_keys_configured() -> bool {
    global_kirk()
        .lock()
        .map(|g| {
            g.cmd1_master_key.is_some()
                || !g.prx_tags.is_empty()
                || !g.mode_keys.is_empty()
                || !g.key_slots.is_empty()
        })
        .unwrap_or(false)
}

fn parse_hex_or_dec_u32(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u32::from_str_radix(hex, 16).map_err(|e| format!("Valor u32 hex inválido '{raw}': {e}"))
    } else {
        trimmed
            .parse::<u32>()
            .map_err(|e| format!("Valor u32 inválido '{raw}': {e}"))
    }
}

fn parse_hex_16(raw: &str) -> Result<[u8; 16], String> {
    let clean: String = raw.chars().filter(|c| !c.is_whitespace() && *c != ':').collect();
    if clean.len() != 32 {
        return Err(format!("Clave AES debe tener 32 caracteres hex (recibido {})", clean.len()));
    }
    let mut out = [0u8; 16];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&clean[i * 2..i * 2 + 2], 16)
            .map_err(|e| format!("Hex inválido en clave AES: {e}"))?;
    }
    Ok(out)
}

impl KirkEngine {
    /// Ejecuta Kirk CMD1 (descifrado AES-128-CBC con verificación CMAC de cabecera y datos).
    pub fn cmd1_decrypt(&self, buf: &mut [u8], verify_cmac: bool) -> CoreResult<Vec<u8>> {
        let master_key = self.cmd1_master_key.ok_or_else(|| {
            CoreError::ElfLoad("Kirk CMD1 requiere clave maestra configurada".into())
        })?;
        if buf.len() < 0x90 {
            return Err(CoreError::ElfLoad("Buffer Kirk CMD1 menor de 0x90 bytes".into()));
        }

        // 1. Descifrar AES_key (0..16) y CMAC_key (16..32) con la clave maestra CMD1
        let mut keys_block = [0u8; 32];
        keys_block.copy_from_slice(&buf[0x00..0x20]);
        aes128_cbc_decrypt(&master_key, &[0u8; 16], &mut keys_block);

        let mut data_aes_key = [0u8; 16];
        let mut data_cmac_key = [0u8; 16];
        data_aes_key.copy_from_slice(&keys_block[0..16]);
        data_cmac_key.copy_from_slice(&keys_block[16..32]);

        let mode = u32::from_le_bytes([buf[0x50], buf[0x51], buf[0x52], buf[0x53]]);
        if mode != KIRK_CMD_DECRYPT_PRIVATE {
            return Err(CoreError::ElfLoad(format!("Modo Kirk CMD1 no soportado: {mode}")));
        }

        // Guardar último bloque cifrado de cabecera (0x80..0x90) como IV para continuar CBC en 0x90..
        let mut payload_iv = [0u8; 16];
        payload_iv.copy_from_slice(&buf[0x80..0x90]);

        // 2. Descifrar parámetros de cabecera (0x60..0x90)
        aes128_cbc_decrypt(&data_aes_key, &[0u8; 16], &mut buf[0x60..0x90]);

        if verify_cmac {
            let expected_hdr_cmac = aes128_cmac(&data_cmac_key, &buf[0x60..0x90]);
            if expected_hdr_cmac != buf[0x20..0x30] {
                return Err(CoreError::ElfLoad(
                    "Fallo de verificación CMAC en cabecera Kirk CMD1".into(),
                ));
            }
        }

        let data_size = u32::from_le_bytes([buf[0x60], buf[0x61], buf[0x62], buf[0x63]]) as usize;
        let data_offset = u32::from_le_bytes([buf[0x64], buf[0x65], buf[0x66], buf[0x67]]) as usize;

        let total_span = data_offset.saturating_add(data_size);
        let aligned_span = (total_span + 15) & !15;
        if 0x90usize.saturating_add(aligned_span) > buf.len() {
            return Err(CoreError::ElfLoad(
                "Tamaño de payload Kirk CMD1 excede el contenedor".into(),
            ));
        }

        if aligned_span > 0 {
            aes128_cbc_decrypt(
                &data_aes_key,
                &payload_iv,
                &mut buf[0x90..0x90 + aligned_span],
            );
        }

        if verify_cmac {
            let chk_len = (0x30usize + aligned_span).min(buf.len() - 0x60);
            let expected_data_cmac = aes128_cmac(&data_cmac_key, &buf[0x60..0x60 + chk_len]);
            if expected_data_cmac != buf[0x30..0x40] {
                return Err(CoreError::ElfLoad(
                    "Fallo de verificación CMAC en datos Kirk CMD1".into(),
                ));
            }
        }

        let start = 0x90 + data_offset;
        let end = start + data_size;
        Ok(buf[start..end].to_vec())
    }

    /// Ejecuta Kirk CMD4/5/7/8 (cifrado o descifrado AES-128-CBC con IV=0 usando slot o FuseID).
    pub fn cmd4_or_cmd7(&self, cmd: u32, buf: &mut [u8]) -> CoreResult<()> {
        if buf.len() < 0x14 {
            return Err(CoreError::ElfLoad("Cabecera Kirk CMD4/5/7/8 incompleta".into()));
        }
        let keyseed = u32::from_le_bytes([buf[0x0C], buf[0x0D], buf[0x0E], buf[0x0F]]);
        let data_size = u32::from_le_bytes([buf[0x10], buf[0x11], buf[0x12], buf[0x13]]) as usize;
        let aligned = (data_size + 15) & !15;
        if 0x14usize.saturating_add(aligned) > buf.len() {
            return Err(CoreError::ElfLoad("Payload Kirk CMD4/5/7/8 fuera de rango".into()));
        }

        let key = match cmd {
            KIRK_CMD_ENCRYPT_IV_FUSE | KIRK_CMD_DECRYPT_IV_FUSE => self
                .key_slots
                .get(&keyseed)
                .copied()
                .unwrap_or(self.fuse_id),
            _ => *self.key_slots.get(&keyseed).ok_or_else(|| {
                CoreError::ElfLoad(format!("Slot de clave Kirk 0x{keyseed:02X} no configurado"))
            })?,
        };

        match cmd {
            KIRK_CMD_ENCRYPT_IV_0 | KIRK_CMD_ENCRYPT_IV_FUSE => {
                aes128_cbc_encrypt(&key, &[0u8; 16], &mut buf[0x14..0x14 + aligned])
            }
            KIRK_CMD_DECRYPT_IV_0 | KIRK_CMD_DECRYPT_IV_FUSE => {
                aes128_cbc_decrypt(&key, &[0u8; 16], &mut buf[0x14..0x14 + aligned])
            }
            _ => return Err(CoreError::ElfLoad(format!("Comando Kirk inválido: {cmd}"))),
        }
        Ok(())
    }

    /// Ejecuta Kirk CMD11 (SHA-1 sobre `[u32 size][datos...]` escribiendo 20 bytes al inicio del buffer).
    pub fn cmd11_sha1(&self, buf: &mut [u8]) -> CoreResult<()> {
        if buf.len() < 4 {
            return Err(CoreError::ElfLoad("Buffer Kirk CMD11 menor de 4 bytes".into()));
        }
        let size = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        if 4usize.saturating_add(size) > buf.len() || buf.len() < 20 {
            return Err(CoreError::ElfLoad("Payload Kirk CMD11 fuera de rango".into()));
        }
        let digest = sha1_digest(&buf[4..4 + size]);
        buf[..20].copy_from_slice(&digest);
        Ok(())
    }

    /// Ejecuta Kirk CMD14 (generador pseudoaleatorio determinista de 20 bytes).
    pub fn cmd14_prng(&mut self, out: &mut [u8]) {
        if self.prng_state == 0 {
            self.prng_state = 0x6E6F_7661_5053_5021;
        }
        for chunk in out.chunks_mut(8) {
            let mut x = self.prng_state;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.prng_state = x;
            let bytes = x.to_le_bytes();
            let n = chunk.len();
            chunk.copy_from_slice(&bytes[..n]);
        }
    }

    /// Despachador general de comandos Kirk utilizados por `~PSP` y `sceUtilsBufferCopyWithRange`.
    pub fn execute_kirk_cmd(
        &mut self,
        cmd: u32,
        in_buf: &[u8],
        out_buf: &mut [u8],
    ) -> CoreResult<usize> {
        match cmd {
            KIRK_CMD_DECRYPT_PRIVATE => {
                let mut work = in_buf.to_vec();
                let dec = self.cmd1_decrypt(&mut work, false)?;
                let copy_len = dec.len().min(out_buf.len());
                out_buf[..copy_len].copy_from_slice(&dec[..copy_len]);
                Ok(copy_len)
            }
            KIRK_CMD_ENCRYPT_IV_0
            | KIRK_CMD_ENCRYPT_IV_FUSE
            | KIRK_CMD_DECRYPT_IV_0
            | KIRK_CMD_DECRYPT_IV_FUSE => {
                let mut work = in_buf.to_vec();
                self.cmd4_or_cmd7(cmd, &mut work)?;
                let payload = work.get(0x14..).unwrap_or(&[]);
                let copy_len = payload.len().min(out_buf.len());
                out_buf[..copy_len].copy_from_slice(&payload[..copy_len]);
                Ok(copy_len)
            }
            KIRK_CMD_PRIV_SIGN_CHECK => {
                if in_buf.len() < 0x90 {
                    return Err(CoreError::ElfLoad("CMD10 cabecera incompleta".into()));
                }
                Ok(0)
            }
            KIRK_CMD_SHA1_HASH => {
                let mut work = in_buf.to_vec();
                self.cmd11_sha1(&mut work)?;
                let copy_len = 20.min(out_buf.len());
                out_buf[..copy_len].copy_from_slice(&work[..copy_len]);
                Ok(copy_len)
            }
            KIRK_CMD_PRNG => {
                self.cmd14_prng(out_buf);
                Ok(out_buf.len())
            }
            _ => Err(CoreError::ElfLoad(format!("Comando Kirk no implementado: CMD{cmd}"))),
        }
    }

    /// Descifra un módulo `~PSP` comercial usando `tag` exacto o regla por `decrypt_mode`.
    pub fn decrypt_psp_prx(&self, raw: &[u8], info: &PspHeaderInfo) -> CoreResult<Vec<u8>> {
        if raw.len() < 0x150 {
            return Err(CoreError::ElfLoad("Archivo ~PSP demasiado corto".into()));
        }

        let resolved_key: PrxTagKey = if let Some(entry) = self.prx_tags.get(&info.tag) {
            entry.clone()
        } else if let Some(rule) = self.mode_keys.get(&info.decrypt_mode) {
            PrxTagKey {
                tag: info.tag,
                key: rule.key,
                code: rule.code,
                tag_type: rule.tag_type,
                xor_seed: rule.xor_seed,
            }
        } else {
            return Err(CoreError::ElfLoad(format!(
                "~PSP '{}' tag=0x{:08X} mode=0x{:02X} comp=0x{:04X} sin clave configurada",
                info.mod_name, info.tag, info.decrypt_mode, info.comp_attribute
            )));
        };

        let psp_size = (info.psp_size as usize).clamp(0x150, raw.len());
        let work = &raw[..psp_size];

        // Des-scrambling de cabecera ~PSP (0x150 bytes) -> bloque Kirk CMD1 de 0x90 bytes + payload
        let mut scrambled = [0u8; 0x90];
        let mut tmp_key_block = [0u8; 0x14 + 0x80];

        match resolved_key.tag_type {
            0 => {
                for (dst, (src, k)) in scrambled[0x00..0x10]
                    .iter_mut()
                    .zip(work[0xD4..0xE4].iter().zip(resolved_key.key.iter()))
                {
                    *dst = *src ^ *k;
                }
                scrambled[0x10..0x7C].copy_from_slice(&work[0xE4..0x150]);
                scrambled[0x7C..0x90].copy_from_slice(&work[0x80..0x94]);
            }
            2 => {
                // Variante tag_type 2 (juegos 2.60+ / 3.xx-6.xx con xor_seed adicional)
                for i in 0..0x5C {
                    let seed = resolved_key.xor_seed.map(|s| s[i & 0x0F]).unwrap_or(0);
                    tmp_key_block[0x14 + i] = work[0xD4 + i] ^ resolved_key.key[i & 0x0F] ^ seed;
                }
                tmp_key_block[0x00..0x04].copy_from_slice(&5u32.to_le_bytes());
                tmp_key_block[0x0C..0x10].copy_from_slice(&(resolved_key.code as u32).to_le_bytes());
                tmp_key_block[0x10..0x14].copy_from_slice(&0x60u32.to_le_bytes());
                if self.key_slots.contains_key(&(resolved_key.code as u32)) {
                    self.cmd4_or_cmd7(KIRK_CMD_DECRYPT_IV_0, &mut tmp_key_block)?;
                }
                for (dst, (src, k)) in scrambled[0x00..0x60]
                    .iter_mut()
                    .zip(tmp_key_block[0x14..0x74].iter().zip(resolved_key.key.iter().cycle()))
                {
                    *dst = *src ^ *k;
                }
                scrambled[0x60..0x90].copy_from_slice(&work[0x80..0xB0]);
            }
            3 => {
                // Variante tag_type 3: CMD7 sobre 0xD4..0x150 y mezcla de cabecera desde 0x80..0xB0
                for i in 0..0x7C {
                    tmp_key_block[0x14 + i] = work[0xD4 + i] ^ resolved_key.key[i & 0x0F];
                }
                tmp_key_block[0x00..0x04].copy_from_slice(&5u32.to_le_bytes());
                tmp_key_block[0x0C..0x10].copy_from_slice(&(resolved_key.code as u32).to_le_bytes());
                tmp_key_block[0x10..0x14].copy_from_slice(&0x80u32.to_le_bytes());
                if self.key_slots.contains_key(&(resolved_key.code as u32)) {
                    self.cmd4_or_cmd7(KIRK_CMD_DECRYPT_IV_0, &mut tmp_key_block)?;
                }
                scrambled[0x00..0x60].copy_from_slice(&tmp_key_block[0x14..0x74]);
                for (i, dst) in scrambled[0x60..0x90].iter_mut().enumerate() {
                    let seed = resolved_key.xor_seed.map(|s| s[i & 0x0F]).unwrap_or(0);
                    *dst = work[0x80 + i] ^ seed;
                }
            }
            _ => {
                // Tipo estándar (tag_type 1): XOR con tag key + Kirk CMD7 con code
                for i in 0..0x5C {
                    tmp_key_block[0x14 + i] = work[0xD4 + i] ^ resolved_key.key[i & 0x0F];
                }
                tmp_key_block[0x00..0x04].copy_from_slice(&5u32.to_le_bytes());
                tmp_key_block[0x0C..0x10].copy_from_slice(&(resolved_key.code as u32).to_le_bytes());
                tmp_key_block[0x10..0x14].copy_from_slice(&0x60u32.to_le_bytes());
                if self.key_slots.contains_key(&(resolved_key.code as u32)) {
                    self.cmd4_or_cmd7(KIRK_CMD_DECRYPT_IV_0, &mut tmp_key_block)?;
                }
                scrambled[0x00..0x60].copy_from_slice(&tmp_key_block[0x14..0x74]);
                scrambled[0x60..0x90].copy_from_slice(&work[0x80..0xB0]);
            }
        }

        // Armar buffer continuo para Kirk CMD1: [0x90 cabecera Kirk] + [payload desde 0x150]
        let payload_len = psp_size - 0x150;
        let padded_payload = (payload_len + 15) & !15;
        let mut kirk_buf = vec![0u8; 0x90 + padded_payload];
        kirk_buf[0..0x90].copy_from_slice(&scrambled);
        kirk_buf[0x90..0x90 + payload_len].copy_from_slice(&work[0x150..psp_size]);

        self.cmd1_decrypt(&mut kirk_buf, false)
    }
}

/// Normaliza un puntero leído desde un módulo PRX en RAM para evitar la doble suma de `base_bias`.
/// Si `apply_mips_relocations` ya lo reubicó (>= `MAIN_RAM_BASE`), se devuelve tal cual.
#[inline]
pub fn resolve_prx_ptr(raw_ptr: u32, base_bias: u32) -> u32 {
    if raw_ptr == 0 || base_bias == 0 || raw_ptr >= MAIN_RAM_BASE {
        raw_ptr
    } else {
        raw_ptr.wrapping_add(base_bias)
    }
}

/// Reubica una dirección virtual de sección o segmento `PT_LOAD` de un PRX (incluso cuando `vaddr == 0`).
#[inline]
pub fn rebase_prx_vaddr(vaddr: u32, base_bias: u32) -> u32 {
    if base_bias == 0 || vaddr >= MAIN_RAM_BASE {
        vaddr
    } else {
        vaddr.wrapping_add(base_bias)
    }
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

    let elf_size = u32::from_le_bytes([bytes[0x28], bytes[0x29], bytes[0x2A], bytes[0x2B]]);
    let psp_size = u32::from_le_bytes([bytes[0x2C], bytes[0x2D], bytes[0x2E], bytes[0x2F]]);
    let boot_entry = u32::from_le_bytes([bytes[0x30], bytes[0x31], bytes[0x32], bytes[0x33]]);
    let modinfo_offset = u32::from_le_bytes([bytes[0x34], bytes[0x35], bytes[0x36], bytes[0x37]]);
    let bss_size = u32::from_le_bytes([bytes[0x38], bytes[0x39], bytes[0x3A], bytes[0x3B]]);
    let devkit_version = u32::from_le_bytes([bytes[0x78], bytes[0x79], bytes[0x7A], bytes[0x7B]]);
    let decrypt_mode = bytes[0x7C];
    let tag = u32::from_le_bytes([bytes[0xD0], bytes[0xD1], bytes[0xD2], bytes[0xD3]]);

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
        decrypt_mode,
        tag,
    })
}

fn try_decompress_payload(payload: &[u8]) -> Option<Vec<u8>> {
    if payload.starts_with(b"\x7FELF") {
        return Some(payload.to_vec());
    }
    if payload.starts_with(&[0x1F, 0x8B]) {
        let mut dec = GzDecoder::new(payload);
        let mut out = Vec::new();
        if dec.read_to_end(&mut out).is_ok() && out.starts_with(b"\x7FELF") {
            return Some(out);
        }
    }
    if payload.starts_with(&[0x78]) {
        let mut dec = ZlibDecoder::new(payload);
        let mut out = Vec::new();
        if dec.read_to_end(&mut out).is_ok() && out.starts_with(b"\x7FELF") {
            return Some(out);
        }
    }
    if let Some(out) = decompress_rlz(payload)
        && out.starts_with(b"\x7FELF")
    {
        return Some(out);
    }
    if let Some(out) = decompress_kl4e(payload)
        && out.starts_with(b"\x7FELF")
    {
        return Some(out);
    }
    None
}

/// Descompresor KL4E (`"KL4E"` + cabecera de 5 bytes) con soporte de modo Stored y Range Coder LZ77 adaptativo.
pub fn decompress_kl4e(input: &[u8]) -> Option<Vec<u8>> {
    let stream = if input.starts_with(b"KL4E") {
        &input[4..]
    } else {
        input
    };
    if stream.len() < 5 {
        return None;
    }

    let flags = stream[0];
    let word = u32::from_be_bytes([stream[1], stream[2], stream[3], stream[4]]);

    // Modo Stored (bit 7 = 1): `word` es el tamaño exacto descomprimido en big-endian.
    if (flags & 0x80) != 0 {
        let raw_len = word as usize;
        if raw_len == 0 || raw_len > 32 * 1024 * 1024 || 5 + raw_len > stream.len() {
            return None;
        }
        return Some(stream[5..5 + raw_len].to_vec());
    }

    // Modo Comprimido: Range Coder binario adaptativo KL4E
    let init_prob = 0x80u8.wrapping_sub(((flags >> 3) & 0x03) << 4);
    let lit_shift = (flags & 0x07) as usize;
    let mut rc = Kl4eRangeDecoder {
        data: &stream[5..],
        pos: 0,
        range: 0xFFFF_FFFF,
        code: word,
    };

    let mut is_match_probs = vec![init_prob; 8];
    let mut lit_probs = vec![init_prob; 8 * 255];
    let mut copy_count_probs = vec![init_prob; 16];
    let mut short_match_probs = vec![init_prob; 8];
    let mut dist_tree_probs = vec![init_prob; 64];

    let mut out = Vec::with_capacity(4096);
    let mut prev_byte: u8 = 0;

    for _ in 0..(32 * 1024 * 1024) {
        let ctx_align = out.len() & 7;
        let is_match = rc.decode_bit(&mut is_match_probs[ctx_align]);
        if !is_match {
            // Decodificación de literal con contexto combinado `(align << 8 | prev_byte) >> lit_shift`
            let ctx = ((ctx_align << 8) | (prev_byte as usize)) >> lit_shift;
            let bucket = ctx & 7;
            let base = bucket * 255;
            let mut symbol = 1usize;
            while symbol < 256 {
                let prob_idx = base + (symbol - 1);
                let bit = rc.decode_bit(&mut lit_probs[prob_idx]);
                symbol = (symbol << 1) | (bit as usize);
            }
            let b = (symbol & 0xFF) as u8;
            out.push(b);
            prev_byte = b;
        } else {
            // Decodificación de longitud (categoría unaria + bits adicionales)
            let mut len_cat = 0usize;
            while len_cat < 7 && rc.decode_bit(&mut copy_count_probs[len_cat]) {
                len_cat += 1;
            }
            let copy_count = if len_cat == 0 {
                1usize
            } else {
                let mut v = 1usize << (len_cat - 1);
                for bit_i in (0..(len_cat - 1)).rev() {
                    let b = rc.decode_bit(&mut copy_count_probs[8 + (bit_i & 7)]);
                    if b {
                        v |= 1 << bit_i;
                    }
                }
                v.min(255)
            };

            if copy_count == 0xFF {
                break;
            }

            let is_short = rc.decode_bit(&mut short_match_probs[ctx_align]);
            let max_dist_bits = if is_short { 6 } else { 8 };
            let mut dist_bits = 0usize;
            while dist_bits < max_dist_bits && rc.decode_bit(&mut dist_tree_probs[dist_bits]) {
                dist_bits += 1;
            }
            let mut dist = if dist_bits == 0 {
                0usize
            } else {
                let mut d = 1usize << (dist_bits - 1);
                for bit_i in (0..(dist_bits - 1)).rev() {
                    if rc.decode_uniform_bit() {
                        d |= 1 << bit_i;
                    }
                }
                d
            };
            dist = dist.saturating_add(1);
            if dist > out.len() {
                return None;
            }
            for _ in 0..=copy_count {
                if out.len() >= 32 * 1024 * 1024 {
                    return None;
                }
                let b = out[out.len() - dist];
                out.push(b);
                prev_byte = b;
            }
        }
    }

    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

struct Kl4eRangeDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
}

impl<'a> Kl4eRangeDecoder<'a> {
    #[inline]
    fn normalize(&mut self) {
        while self.range < 0x0100_0000 {
            let next = self.data.get(self.pos).copied().unwrap_or(0) as u32;
            if self.pos < self.data.len() {
                self.pos += 1;
            }
            self.code = (self.code << 8) | next;
            self.range <<= 8;
        }
    }

    #[inline]
    fn decode_bit(&mut self, prob: &mut u8) -> bool {
        self.normalize();
        let p = (*prob as u32).clamp(1, 255);
        let bound = (self.range >> 8).wrapping_mul(p);
        if self.code < bound {
            self.range = bound;
            let delta = ((256 - p) >> 5).max(1) as u8;
            *prob = prob.saturating_add(delta).min(255);
            false
        } else {
            self.range = self.range.saturating_sub(bound);
            self.code = self.code.saturating_sub(bound);
            let delta = (p >> 5).max(1) as u8;
            *prob = prob.saturating_sub(delta).max(1);
            true
        }
    }

    #[inline]
    fn decode_uniform_bit(&mut self) -> bool {
        self.normalize();
        self.range >>= 1;
        if self.code >= self.range {
            self.code = self.code.saturating_sub(self.range);
            true
        } else {
            false
        }
    }
}

/// Descompresor RLZ usado en módulos `~PSP` modernos comprimidos tras el descifrado Kirk.
fn decompress_rlz(input: &[u8]) -> Option<Vec<u8>> {
    if input.len() < 16 || !input.starts_with(b"RLZ") {
        return None;
    }
    let unpacked_size = u32::from_le_bytes([input[8], input[9], input[10], input[11]]) as usize;
    if unpacked_size == 0 || unpacked_size > 32 * 1024 * 1024 {
        return None;
    }
    let mut out = Vec::with_capacity(unpacked_size);
    let mut pos = 16usize;
    let mut flags: u32 = 0;
    let mut flag_bits = 0u8;

    while out.len() < unpacked_size && pos < input.len() {
        if flag_bits == 0 {
            flags = input[pos] as u32;
            pos += 1;
            flag_bits = 8;
        }
        let bit = (flags & 1) != 0;
        flags >>= 1;
        flag_bits -= 1;

        if bit {
            out.push(input[pos]);
            pos += 1;
        } else {
            if pos + 1 >= input.len() {
                break;
            }
            let b0 = input[pos] as usize;
            let b1 = input[pos + 1] as usize;
            pos += 2;
            let dist = ((b1 & 0xF0) << 4) | b0;
            let len = (b1 & 0x0F) + 3;
            if dist == 0 || dist > out.len() {
                return None;
            }
            for _ in 0..len {
                if out.len() >= unpacked_size {
                    break;
                }
                let byte = out[out.len() - dist];
                out.push(byte);
            }
        }
    }

    if out.len() == unpacked_size {
        Some(out)
    } else {
        None
    }
}

/// Ejecuta un comando Kirk directamente sobre buffers de memoria (soporte para HLE / PRX).
pub fn kirk_execute_command(cmd: u32, in_buf: &[u8], out_buf: &mut [u8]) -> CoreResult<usize> {
    let mut guard = global_kirk()
        .lock()
        .map_err(|_| CoreError::ElfLoad("No se pudo bloquear KirkEngine".into()))?;
    guard.execute_kirk_cmd(cmd, in_buf, out_buf)
}

/// Inspecciona el binario recibido (`\x7FELF` o `~PSP`), descifrando vía Kirk cuando hay claves configuradas
/// y descomprimiendo payloads gzip/zlib/RLZ/KL4E, o reportando metadatos detallados cuando faltan claves.
pub fn unwrap_psp_binary(bytes: &[u8]) -> CoreResult<UnwrappedBinary> {
    if bytes.starts_with(b"\x7FELF") {
        return Ok(UnwrappedBinary::Elf(bytes.to_vec(), None));
    }

    if let Some(info) = inspect_psp_header(bytes) {
        let payload = &bytes[0x150..];
        if let Some(elf) = try_decompress_payload(payload) {
            return Ok(UnwrappedBinary::Elf(elf, Some(info)));
        }

        // Intentar descifrado Kirk con claves registradas en runtime
        if let Ok(kirk) = global_kirk().lock() {
            match kirk.decrypt_psp_prx(bytes, &info) {
                Ok(decrypted) => {
                    if let Some(elf) = try_decompress_payload(&decrypted) {
                        log::info!(
                            "~PSP '{}' descifrado (tag=0x{:08X}, mode=0x{:02X}, {} -> {} bytes ELF)",
                            info.mod_name,
                            info.tag,
                            info.decrypt_mode,
                            bytes.len(),
                            elf.len()
                        );
                        return Ok(UnwrappedBinary::Elf(elf, Some(info)));
                    }
                    log::warn!(
                        "~PSP '{}' descifrado pero el payload no resultó ELF/gzip/zlib/RLZ/KL4E válido",
                        info.mod_name
                    );
                }
                Err(err) => {
                    log::warn!("Descifrado ~PSP falló: {err}");
                }
            }
            // Fallback: bloque Kirk CMD1 directo a partir de 0x150 si el usuario proveyó clave maestra CMD1
            if kirk.cmd1_master_key.is_some() && payload.len() >= 0x90 {
                let mut cmd1_buf = payload.to_vec();
                if let Ok(decrypted) = kirk.cmd1_decrypt(&mut cmd1_buf, false)
                    && let Some(elf) = try_decompress_payload(&decrypted)
                {
                    return Ok(UnwrappedBinary::Elf(elf, Some(info)));
                }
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
        .map(|ph| rebase_prx_vaddr(ph.p_vaddr as u32, base_bias))
        .collect();

    let mut applied = 0usize;
    let mut pending_hi16: Vec<(u32, u32)> = Vec::new();
    let mut last_hi_seen = false;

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
            let r_offset = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
            let r_info = u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]);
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
                    last_hi_seen = false;
                }
                // R_MIPS_LO16
                6 => {
                    let lo_val = (instr as i16) as i32;
                    if !pending_hi16.is_empty() {
                        for (hi_addr, hi_base) in pending_hi16.drain(..) {
                            let hi_instr = cpu.memory.read_u32(hi_addr);
                            let hi_val = ((hi_instr & 0xFFFF) << 16) as i32;
                            last_hi_seen = true;
                            let full = (hi_val.wrapping_add(lo_val) as u32).wrapping_add(hi_base);
                            let new_hi = (full.wrapping_add(0x8000) >> 16) & 0xFFFF;
                            cpu.memory.write_u32(hi_addr, (hi_instr & 0xFFFF_0000) | new_hi);
                            applied += 1;
                        }
                    } else if last_hi_seen {
                        // Segundo R_MIPS_LO16 compartido para un mismo HI16: sólo actualizar LO16
                    }
                    let new_lo = (lo_val as u32).wrapping_add(addr_base) & 0xFFFF;
                    cpu.memory.write_u32(target_addr, (instr & 0xFFFF_0000) | new_lo);
                    applied += 1;
                }
                // R_MIPS_GPREL16 (no requiere ajuste de base cuando $gp se relocaliza con el módulo)
                7 => {}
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
/// Usa `resolve_prx_ptr` para evitar sumar `base_bias` dos veces si `R_MIPS_32` ya reubicó la tabla.
pub fn parse_lib_ent_exports(elf: &Elf<'_>, base_bias: u32, cpu: &CpuCore) -> Vec<PrxExport> {
    let mut exports = Vec::new();
    for sh in &elf.section_headers {
        let Some(name) = elf.shdr_strtab.get_at(sh.sh_name) else {
            continue;
        };
        if name != ".lib.ent" {
            continue;
        }
        let sec_addr = rebase_prx_vaddr(sh.sh_addr as u32, base_bias);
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
                let resolved_name_ptr = resolve_prx_ptr(lib_name_ptr, base_bias);
                cpu.memory.read_cstr(resolved_name_ptr, 64)
            } else {
                "syslib".into()
            };

            if entry_table_ptr != 0 && func_count > 0 {
                let table_base = resolve_prx_ptr(entry_table_ptr, base_bias);
                let total_entries = func_count + var_count;
                for idx in 0..func_count {
                    let nid = cpu.memory.read_u32(table_base.wrapping_add(idx * 4));
                    let raw_fn = cpu
                        .memory
                        .read_u32(table_base.wrapping_add((total_entries + idx) * 4));
                    let func_addr = resolve_prx_ptr(raw_fn, base_bias);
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

// ============================================================================
// Implementación limpia en Rust puro de AES-128 (ECB/CBC/CMAC) y SHA-1
// ============================================================================

#[rustfmt::skip]
const AES_SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

#[rustfmt::skip]
const AES_INV_SBOX: [u8; 256] = [
    0x52, 0x09, 0x6a, 0xd5, 0x30, 0x36, 0xa5, 0x38, 0xbf, 0x40, 0xa3, 0x9e, 0x81, 0xf3, 0xd7, 0xfb,
    0x7c, 0xe3, 0x39, 0x82, 0x9b, 0x2f, 0xff, 0x87, 0x34, 0x8e, 0x43, 0x44, 0xc4, 0xde, 0xe9, 0xcb,
    0x54, 0x7b, 0x94, 0x32, 0xa6, 0xc2, 0x23, 0x3d, 0xee, 0x4c, 0x95, 0x0b, 0x42, 0xfa, 0xc3, 0x4e,
    0x08, 0x2e, 0xa1, 0x66, 0x28, 0xd9, 0x24, 0xb2, 0x76, 0x5b, 0xa2, 0x49, 0x6d, 0x8b, 0xd1, 0x25,
    0x72, 0xf8, 0xf6, 0x64, 0x86, 0x68, 0x98, 0x16, 0xd4, 0xa4, 0x5c, 0xcc, 0x5d, 0x65, 0xb6, 0x92,
    0x6c, 0x70, 0x48, 0x50, 0xfd, 0xed, 0xb9, 0xda, 0x5e, 0x15, 0x46, 0x57, 0xa7, 0x8d, 0x9d, 0x84,
    0x90, 0xd8, 0xab, 0x00, 0x8c, 0xbc, 0xd3, 0x0a, 0xf7, 0xe4, 0x58, 0x05, 0xb8, 0xb3, 0x45, 0x06,
    0xd0, 0x2c, 0x1e, 0x8f, 0xca, 0x3f, 0x0f, 0x02, 0xc1, 0xaf, 0xbd, 0x03, 0x01, 0x13, 0x8a, 0x6b,
    0x3a, 0x91, 0x11, 0x41, 0x4f, 0x67, 0xdc, 0xea, 0x97, 0xf2, 0xcf, 0xce, 0xf0, 0xb4, 0xe6, 0x73,
    0x96, 0xac, 0x74, 0x22, 0xe7, 0xad, 0x35, 0x85, 0xe2, 0xf9, 0x37, 0xe8, 0x1c, 0x75, 0xdf, 0x6e,
    0x47, 0xf1, 0x1a, 0x71, 0x1d, 0x29, 0xc5, 0x89, 0x6f, 0xb7, 0x62, 0x0e, 0xaa, 0x18, 0xbe, 0x1b,
    0xfc, 0x56, 0x3e, 0x4b, 0xc6, 0xd2, 0x79, 0x20, 0x9a, 0xdb, 0xc0, 0xfe, 0x78, 0xcd, 0x5a, 0xf4,
    0x1f, 0xdd, 0xa8, 0x33, 0x88, 0x07, 0xc7, 0x31, 0xb1, 0x12, 0x10, 0x59, 0x27, 0x80, 0xec, 0x5f,
    0x60, 0x51, 0x7f, 0xa9, 0x19, 0xb5, 0x4a, 0x0d, 0x2d, 0xe5, 0x7a, 0x9f, 0x93, 0xc9, 0x9c, 0xef,
    0xa0, 0xe0, 0x3b, 0x4d, 0xae, 0x2a, 0xf5, 0xb0, 0xc8, 0xeb, 0xbb, 0x3c, 0x83, 0x53, 0x99, 0x61,
    0x17, 0x2b, 0x04, 0x7e, 0xba, 0x77, 0xd6, 0x26, 0xe1, 0x69, 0x14, 0x63, 0x55, 0x21, 0x0c, 0x7d,
];

const AES_RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1B, 0x36];

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ (((x >> 7) & 1) * 0x1B)
}

#[inline]
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    p
}

fn aes128_expand_key(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut rk = [[0u8; 16]; 11];
    rk[0] = *key;
    for round in 0..10 {
        let prev = rk[round];
        let mut next = [0u8; 16];
        next[0] = prev[0] ^ AES_SBOX[prev[13] as usize] ^ AES_RCON[round];
        next[1] = prev[1] ^ AES_SBOX[prev[14] as usize];
        next[2] = prev[2] ^ AES_SBOX[prev[15] as usize];
        next[3] = prev[3] ^ AES_SBOX[prev[12] as usize];
        for i in 4..16 {
            next[i] = prev[i] ^ next[i - 4];
        }
        rk[round + 1] = next;
    }
    rk
}

fn add_round_key(state: &mut [u8; 16], rk: &[u8; 16]) {
    for (s, k) in state.iter_mut().zip(rk.iter()) {
        *s ^= *k;
    }
}

fn aes128_encrypt_block(rk: &[[u8; 16]; 11], block: &mut [u8; 16]) {
    add_round_key(block, &rk[0]);
    for round in 1..=10 {
        for b in block.iter_mut() {
            *b = AES_SBOX[*b as usize];
        }
        // ShiftRows
        block.swap(1, 5);
        block.swap(5, 9);
        block.swap(9, 13);
        block.swap(2, 10);
        block.swap(6, 14);
        block.swap(11, 15);
        block.swap(7, 11);
        block.swap(3, 7);
        if round < 10 {
            for col in 0..4 {
                let c = col * 4;
                let (s0, s1, s2, s3) = (block[c], block[c + 1], block[c + 2], block[c + 3]);
                block[c] = gf_mul(s0, 2) ^ gf_mul(s1, 3) ^ s2 ^ s3;
                block[c + 1] = s0 ^ gf_mul(s1, 2) ^ gf_mul(s2, 3) ^ s3;
                block[c + 2] = s0 ^ s1 ^ gf_mul(s2, 2) ^ gf_mul(s3, 3);
                block[c + 3] = gf_mul(s0, 3) ^ s1 ^ s2 ^ gf_mul(s3, 2);
            }
        }
        add_round_key(block, &rk[round]);
    }
}

fn aes128_decrypt_block(rk: &[[u8; 16]; 11], block: &mut [u8; 16]) {
    add_round_key(block, &rk[10]);
    for round in (0..10).rev() {
        // InvShiftRows
        block.swap(13, 9);
        block.swap(9, 5);
        block.swap(5, 1);
        block.swap(2, 10);
        block.swap(6, 14);
        block.swap(3, 7);
        block.swap(7, 11);
        block.swap(11, 15);
        for b in block.iter_mut() {
            *b = AES_INV_SBOX[*b as usize];
        }
        add_round_key(block, &rk[round]);
        if round > 0 {
            for col in 0..4 {
                let c = col * 4;
                let (s0, s1, s2, s3) = (block[c], block[c + 1], block[c + 2], block[c + 3]);
                block[c] = gf_mul(s0, 0x0E) ^ gf_mul(s1, 0x0B) ^ gf_mul(s2, 0x0D) ^ gf_mul(s3, 0x09);
                block[c + 1] = gf_mul(s0, 0x09) ^ gf_mul(s1, 0x0E) ^ gf_mul(s2, 0x0B) ^ gf_mul(s3, 0x0D);
                block[c + 2] = gf_mul(s0, 0x0D) ^ gf_mul(s1, 0x09) ^ gf_mul(s2, 0x0E) ^ gf_mul(s3, 0x0B);
                block[c + 3] = gf_mul(s0, 0x0B) ^ gf_mul(s1, 0x0D) ^ gf_mul(s2, 0x09) ^ gf_mul(s3, 0x0E);
            }
        }
    }
}

pub fn aes128_cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    let rk = aes128_expand_key(key);
    let mut prev = *iv;
    for chunk in data.chunks_exact_mut(16) {
        let mut blk = [0u8; 16];
        for i in 0..16 {
            blk[i] = chunk[i] ^ prev[i];
        }
        aes128_encrypt_block(&rk, &mut blk);
        chunk.copy_from_slice(&blk);
        prev = blk;
    }
}

pub fn aes128_cbc_decrypt(key: &[u8; 16], iv: &[u8; 16], data: &mut [u8]) {
    let rk = aes128_expand_key(key);
    let mut prev = *iv;
    for chunk in data.chunks_exact_mut(16) {
        let mut cipher = [0u8; 16];
        cipher.copy_from_slice(chunk);
        let mut plain = cipher;
        aes128_decrypt_block(&rk, &mut plain);
        for i in 0..16 {
            chunk[i] = plain[i] ^ prev[i];
        }
        prev = cipher;
    }
}

fn cmac_left_shift(input: &[u8; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut carry = 0u8;
    for i in (0..16).rev() {
        out[i] = (input[i] << 1) | carry;
        carry = (input[i] >> 7) & 1;
    }
    if (input[0] & 0x80) != 0 {
        out[15] ^= 0x87;
    }
    out
}

pub fn aes128_cmac(key: &[u8; 16], data: &[u8]) -> [u8; 16] {
    let rk = aes128_expand_key(key);
    let mut l = [0u8; 16];
    aes128_encrypt_block(&rk, &mut l);
    let k1 = cmac_left_shift(&l);
    let k2 = cmac_left_shift(&k1);

    let n_blocks = if data.is_empty() { 1 } else { data.len().div_ceil(16) };
    let complete = !data.is_empty() && (data.len() % 16 == 0);

    let mut mac = [0u8; 16];
    for idx in 0..n_blocks {
        let start = idx * 16;
        let end = (start + 16).min(data.len());
        let mut blk = [0u8; 16];
        let slice = &data[start..end];
        blk[..slice.len()].copy_from_slice(slice);

        if idx + 1 == n_blocks {
            if complete {
                for i in 0..16 {
                    blk[i] ^= k1[i];
                }
            } else {
                blk[slice.len()] = 0x80;
                for i in 0..16 {
                    blk[i] ^= k2[i];
                }
            }
        }

        for i in 0..16 {
            mac[i] ^= blk[i];
        }
        aes128_encrypt_block(&rk, &mut mac);
    }
    mac
}

pub fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            let b = i * 4;
            w[i] = u32::from_be_bytes([chunk[b], chunk[b + 1], chunk[b + 2], chunk[b + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write;

    #[test]
    fn aes128_and_cmac_and_sha1_match_nist_vectors() {
        // FIPS-197 Appendix B AES-128
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6,
            0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let mut blk: [u8; 16] = [
            0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d,
            0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37, 0x07, 0x34,
        ];
        let rk = aes128_expand_key(&key);
        aes128_encrypt_block(&rk, &mut blk);
        assert_eq!(
            blk,
            [
                0x39, 0x25, 0x84, 0x1d, 0x02, 0xdc, 0x09, 0xfb,
                0xdc, 0x11, 0x85, 0x97, 0x19, 0x6a, 0x0b, 0x32
            ]
        );
        aes128_decrypt_block(&rk, &mut blk);
        assert_eq!(
            blk,
            [
                0x32, 0x43, 0xf6, 0xa8, 0x88, 0x5a, 0x30, 0x8d,
                0x31, 0x31, 0x98, 0xa2, 0xe0, 0x37, 0x07, 0x34
            ]
        );

        // RFC 4493 CMAC test vector (empty message)
        assert_eq!(
            aes128_cmac(&key, &[]),
            [
                0xbb, 0x1d, 0x69, 0x29, 0xe9, 0x59, 0x37, 0x28,
                0x7f, 0xa3, 0x7d, 0x12, 0x9b, 0x75, 0x67, 0x46
            ]
        );

        // FIPS 180-4 SHA-1("abc")
        assert_eq!(
            sha1_digest(b"abc"),
            [
                0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e,
                0x25, 0x71, 0x78, 0x50, 0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d
            ]
        );
    }

    #[test]
    fn kirk_cmd1_decrypts_synthetic_cbc_payload_with_cmac() {
        let master = [0x11u8; 16];
        let data_aes = [0x22u8; 16];
        let data_cmac = [0x33u8; 16];

        let mut engine = KirkEngine::default();
        engine.cmd1_master_key = Some(master);

        let payload = b"\x7FELF_KIRK_VERIFIED_PAYLOAD_OK!!";
        let aligned = (payload.len() + 15) & !15;
        let mut buf = vec![0u8; 0x90 + aligned];

        // 0x00..0x20: llaves cifradas con master key
        buf[0x00..0x10].copy_from_slice(&data_aes);
        buf[0x10..0x20].copy_from_slice(&data_cmac);
        aes128_cbc_encrypt(&master, &[0u8; 16], &mut buf[0x00..0x20]);

        buf[0x50..0x54].copy_from_slice(&KIRK_CMD_DECRYPT_PRIVATE.to_le_bytes());
        buf[0x60..0x64].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        buf[0x64..0x68].copy_from_slice(&0u32.to_le_bytes());
        buf[0x90..0x90 + payload.len()].copy_from_slice(payload);

        let hdr_cmac = aes128_cmac(&data_cmac, &buf[0x60..0x90]);
        let data_cmac_val = aes128_cmac(&data_cmac, &buf[0x60..0x90 + aligned]);
        buf[0x20..0x30].copy_from_slice(&hdr_cmac);
        buf[0x30..0x40].copy_from_slice(&data_cmac_val);

        aes128_cbc_encrypt(&data_aes, &[0u8; 16], &mut buf[0x60..0x90 + aligned]);

        let out = engine.cmd1_decrypt(&mut buf, true).expect("kirk cmd1");
        assert_eq!(&out, payload);
    }

    #[test]
    fn inspects_encrypted_psp_and_decompresses_gzip_psp() {
        let mut psp = vec![0u8; 0x160];
        psp[0..4].copy_from_slice(b"~PSP");
        psp[0x06..0x08].copy_from_slice(&1u16.to_le_bytes());
        psp[0x0A..0x12].copy_from_slice(b"takeover");
        psp[0x28..0x2C].copy_from_slice(&0x1000u32.to_le_bytes());
        psp[0xD0..0xD4].copy_from_slice(&0xD916_13F0u32.to_le_bytes());

        let UnwrappedBinary::EncryptedPsp(info) = unwrap_psp_binary(&psp).unwrap() else {
            panic!("expected EncryptedPsp");
        };
        assert_eq!(info.mod_name, "takeover");
        assert!(info.is_compressed);
        assert_eq!(info.elf_size, 0x1000);
        assert_eq!(info.tag, 0xD916_13F0);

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

    #[test]
    fn resolve_prx_ptr_avoids_double_relocation() {
        assert_eq!(resolve_prx_ptr(0x0000_1200, MAIN_RAM_BASE), MAIN_RAM_BASE + 0x1200);
        assert_eq!(resolve_prx_ptr(0x0880_1200, 0x0880_0000), 0x0880_1200);
        assert_eq!(resolve_prx_ptr(0, 0x0880_0000), 0);
    }

    #[test]
    fn kl4e_stored_and_kirk_cmd11_work() {
        let elf_stub = b"\x7FELF_KL4E_STORED_OK";
        let mut kl4e = Vec::new();
        kl4e.extend_from_slice(b"KL4E");
        kl4e.push(0x80);
        kl4e.extend_from_slice(&(elf_stub.len() as u32).to_be_bytes());
        kl4e.extend_from_slice(elf_stub);

        let dec = decompress_kl4e(&kl4e).expect("kl4e stored");
        assert_eq!(&dec, elf_stub);

        let mut psp = vec![0u8; 0x150];
        psp[0..4].copy_from_slice(b"~PSP");
        psp[0x0A..0x12].copy_from_slice(b"kl4e_mod");
        psp.extend_from_slice(&kl4e);
        let UnwrappedBinary::Elf(unwrapped, _) = unwrap_psp_binary(&psp).unwrap() else {
            panic!("expected KL4E ~PSP to unwrap");
        };
        assert_eq!(&unwrapped, elf_stub);

        let mut engine = KirkEngine::default();
        let mut sha_buf = vec![0u8; 32];
        sha_buf[0..4].copy_from_slice(&3u32.to_le_bytes());
        sha_buf[4..7].copy_from_slice(b"abc");
        let len = engine.execute_kirk_cmd(KIRK_CMD_SHA1_HASH, &sha_buf, &mut [0u8; 20]);
        assert!(len.is_ok());
    }
}
