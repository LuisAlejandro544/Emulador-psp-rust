//! Analizador binario del formato `\0PSF` (`PARAM.SFO`).
//! Lee la tabla de claves y valores dentro de archivos de juego portátiles para extraer
//! título, identificador de disco, versión, categoría y firmware requerido.

use std::collections::HashMap;
use crate::error::{CoreError, CoreResult};

const PSF_MAGIC: [u8; 4] = [0x00, b'P', b'S', b'F'];

/// Metadatos extraídos desde un bloque `PARAM.SFO`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SfoMetadata {
    pub title: Option<String>,
    pub disc_id: Option<String>,
    pub disc_version: Option<String>,
    pub system_ver: Option<String>,
    pub category: Option<String>,
    pub entries: HashMap<String, String>,
}

fn read_u16_le(buf: &[u8], offset: usize) -> CoreResult<u16> {
    let slice = buf
        .get(offset..offset + 2)
        .ok_or_else(|| CoreError::InvalidSfo("Lectura u16 fuera de rango".into()))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(buf: &[u8], offset: usize) -> CoreResult<u32> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or_else(|| CoreError::InvalidSfo("Lectura u32 fuera de rango".into()))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Parsea los bytes completos de un archivo `PARAM.SFO`.
pub fn parse_sfo(data: &[u8]) -> CoreResult<SfoMetadata> {
    if data.len() < 20 || data[0..4] != PSF_MAGIC {
        return Err(CoreError::InvalidSfo(
            "La firma mágica no corresponde a \\0PSF".into(),
        ));
    }

    let key_table_start = read_u32_le(data, 0x08)? as usize;
    let data_table_start = read_u32_le(data, 0x0C)? as usize;
    let entries_count = read_u32_le(data, 0x10)? as usize;

    if entries_count > 1024 {
        return Err(CoreError::InvalidSfo(
            "Cantidad de entradas PSF fuera de límites razonables".into(),
        ));
    }

    let mut entries = HashMap::new();

    for idx in 0..entries_count {
        let entry_base = 0x14 + idx * 16;
        if entry_base + 16 > data.len() {
            break;
        }

        let key_offset = read_u16_le(data, entry_base)? as usize;
        let data_fmt = read_u16_le(data, entry_base + 2)?;
        let data_len = read_u32_le(data, entry_base + 4)? as usize;
        let data_offset = read_u32_le(data, entry_base + 12)? as usize;

        let abs_key_start = key_table_start.saturating_add(key_offset);
        if abs_key_start >= data.len() {
            continue;
        }
        let key_slice = &data[abs_key_start..];
        let key_end = key_slice.iter().position(|&b| b == 0).unwrap_or(key_slice.len());
        let key = String::from_utf8_lossy(&key_slice[..key_end]).trim().to_string();

        let abs_data_start = data_table_start.saturating_add(data_offset);
        let abs_data_end = abs_data_start.saturating_add(data_len).min(data.len());
        if abs_data_start >= abs_data_end {
            continue;
        }

        let raw_val = &data[abs_data_start..abs_data_end];
        let value = match data_fmt {
            // 0x0204 = UTF-8 null-terminated, 0x0004 = UTF-8 special
            0x0204 | 0x0004 => {
                let nul = raw_val.iter().position(|&b| b == 0).unwrap_or(raw_val.len());
                String::from_utf8_lossy(&raw_val[..nul]).trim().to_string()
            }
            // 0x0404 = int32 little-endian
            0x0404 if raw_val.len() >= 4 => {
                let v = u32::from_le_bytes([raw_val[0], raw_val[1], raw_val[2], raw_val[3]]);
                v.to_string()
            }
            _ => continue,
        };

        if !key.is_empty() {
            entries.insert(key, value);
        }
    }

    Ok(SfoMetadata {
        title: entries.get("TITLE").cloned().filter(|s| !s.is_empty()),
        disc_id: entries.get("DISC_ID").cloned().filter(|s| !s.is_empty()),
        disc_version: entries.get("DISC_VERSION").cloned().filter(|s| !s.is_empty()),
        system_ver: entries.get("SYSTEM_VER").cloned().filter(|s| !s.is_empty()),
        category: entries.get("CATEGORY").cloned().filter(|s| !s.is_empty()),
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_test_sfo(pairs: &[(&str, &str)]) -> Vec<u8> {
        let mut key_table = Vec::new();
        let mut data_table = Vec::new();
        let mut index_entries = Vec::new();

        for (k, v) in pairs {
            let key_off = key_table.len() as u16;
            key_table.extend_from_slice(k.as_bytes());
            key_table.push(0);

            let data_off = data_table.len() as u32;
            let mut val_bytes = v.as_bytes().to_vec();
            val_bytes.push(0);
            let data_len = val_bytes.len() as u32;
            data_table.extend_from_slice(&val_bytes);
            while data_table.len() % 4 != 0 {
                data_table.push(0);
            }

            index_entries.extend_from_slice(&key_off.to_le_bytes());
            index_entries.extend_from_slice(&0x0204u16.to_le_bytes());
            index_entries.extend_from_slice(&data_len.to_le_bytes());
            index_entries.extend_from_slice(&data_len.to_le_bytes());
            index_entries.extend_from_slice(&data_off.to_le_bytes());
        }

        while key_table.len() % 4 != 0 {
            key_table.push(0);
        }

        let key_table_start = 20 + index_entries.len();
        let data_table_start = key_table_start + key_table.len();

        let mut out = Vec::new();
        out.extend_from_slice(&PSF_MAGIC);
        out.extend_from_slice(&0x0000_0101u32.to_le_bytes());
        out.extend_from_slice(&(key_table_start as u32).to_le_bytes());
        out.extend_from_slice(&(data_table_start as u32).to_le_bytes());
        out.extend_from_slice(&(pairs.len() as u32).to_le_bytes());
        out.extend_from_slice(&index_entries);
        out.extend_from_slice(&key_table);
        out.extend_from_slice(&data_table);
        out
    }

    #[test]
    fn parses_valid_sfo_metadata() {
        let sfo = build_test_sfo(&[
            ("TITLE", "Nova Arena Portable"),
            ("DISC_ID", "NPJH00001"),
            ("DISC_VERSION", "1.02"),
        ]);
        let parsed = parse_sfo(&sfo).expect("should parse valid PSF");
        assert_eq!(parsed.title.as_deref(), Some("Nova Arena Portable"));
        assert_eq!(parsed.disc_id.as_deref(), Some("NPJH00001"));
        assert_eq!(parsed.disc_version.as_deref(), Some("1.02"));
    }

    #[test]
    fn rejects_invalid_magic() {
        let err = parse_sfo(b"NOT_PSF_HEADER_DATA_BYTES").unwrap_err();
        assert!(matches!(err, CoreError::InvalidSfo(_)));
    }
}
